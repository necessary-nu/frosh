#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::borrow::Cow;
#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;

use dioxus::prelude::*;

use crate::html_scan::{Edits, Tag, Token, Tokens};

/// Puts the elements of a mounted `Head` in the document's head.
/// `frosh-client` provides it in the root context of every island.
#[cfg(target_arch = "wasm32")]
pub trait HeadHost {
    /// Takes `container` out of the page and keeps the document's head in step
    /// with its children until the returned value is dropped. The first change
    /// to the container has to be the one that fills it.
    fn attach(&self, container: &MountedData) -> Option<Box<dyn Any>>;
}

// [spec:frosh:def:ssr.head-component]
#[component]
pub fn Head(children: Element) -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::markers::Marker;
        let origin = if crate::island::is_inside_island() {
            "island"
        } else {
            "page"
        };
        // What stands between the markers moves to the document's head.
        rsx! {
            Marker { name: "head:{origin}" }
            {children}
            Marker { name: "/head" }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        let host = use_hook(try_consume_context::<Rc<dyn HeadHost>>);
        let attached = use_hook(|| Rc::new(RefCell::new(None)));
        let mut is_hydrated = use_signal(|| false);
        let mut is_attached = use_signal(|| false);
        use_effect(move || is_hydrated.set(true));
        let detached = Rc::clone(&attached);
        use_drop(move || drop(detached.take()));
        rsx! {
            template { "data-frosh-client-head": "true",
                if is_hydrated() {
                    // The elements render after the container has left the page:
                    // a script or stylesheet in the page would load from here.
                    // The attribute tells the host that they have, even if
                    // there are none.
                    div {
                        "data-frosh-attached": is_attached(),
                        onmounted: move |event| {
                            let host = host.as_ref();
                            attached.replace(host.and_then(|host| host.attach(&event.data())));
                            is_attached.set(true);
                        },
                        if is_attached() {
                            {children}
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadElement {
    pub raw: String,
    pub dedup_key: Option<String>,
    /// Whether it comes from a `Head` inside an island.
    pub is_in_island: bool,
}

fn first_tag(raw_element: &str) -> Option<Tag<'_>> {
    Tokens::new(raw_element).find_map(|token| match token {
        Token::Open(tag) => Some(tag),
        _ => None,
    })
}

/// Two spellings of one attribute value have to compare equal.
pub fn decode_attr(value: &str) -> Cow<'_, str> {
    const REFERENCES: [(&str, char); 9] = [
        ("&#34;", '"'),
        ("&#38;", '&'),
        ("&#39;", '\''),
        ("&#60;", '<'),
        ("&#62;", '>'),
        ("&amp;", '&'),
        ("&gt;", '>'),
        ("&lt;", '<'),
        ("&quot;", '"'),
    ];
    if !value.contains('&') {
        return Cow::Borrowed(value);
    }
    let mut decoded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        decoded.push_str(&rest[..at]);
        rest = &rest[at..];
        let reference = REFERENCES
            .iter()
            .find_map(|(name, meaning)| Some((rest.strip_prefix(name)?, *meaning)));
        let (after, meaning) = reference.unwrap_or((&rest[1..], '&'));
        decoded.push(meaning);
        rest = after;
    }
    decoded.push_str(rest);
    Cow::Owned(decoded)
}

/// The name under which an element stands in for another. `computeHeadKey` in
/// `js/page_head.js` gives the same ones.
// [spec:frosh:req:ssr.head-dedup+1]
pub fn compute_head_dedup_key(raw_element: &str) -> Option<String> {
    let tag = first_tag(raw_element)?;
    let value = |name: &str| {
        tag.attr(name)
            .map(|attr| decode_attr(attr.value))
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
        // Every policy in the page applies, so one does not stand in for another.
        if let Some(pragma) = value("http-equiv")
            && !pragma.eq_ignore_ascii_case("content-security-policy")
        {
            return Some(format!("meta:http-equiv:{}", pragma.to_ascii_lowercase()));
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
        elements.push(HeadElement {
            raw,
            dedup_key,
            is_in_island: false,
        });
    }
    elements
}

/// What an element without a key is known by: all of it but its nonce, which
/// belongs to one response.
fn whole_identity(raw_element: &str) -> String {
    let Some(tag) = first_tag(raw_element) else {
        return raw_element.to_owned();
    };
    let mut attrs: Vec<_> = tag
        .attrs()
        .map(|attr| (attr.name.to_ascii_lowercase(), decode_attr(attr.value)))
        .filter(|(name, _)| name != "nonce")
        .collect();
    attrs.sort();
    let name = tag.name.to_ascii_lowercase();
    format!("<{name} {attrs:?}>{}", &raw_element[tag.end..])
}

/// The indices of the elements that count: the last of those with one key, and
/// the first of several equal ones. Each comes with whether only islands have
/// that element.
// [spec:frosh:req:ssr.head-dedup+1]
fn find_winners(elements: &[HeadElement]) -> HashMap<usize, bool> {
    let mut winners = HashMap::new();
    for (index, element) in elements.iter().enumerate() {
        match &element.dedup_key {
            Some(key) => {
                winners.insert(key.clone(), (index, element.is_in_island));
            }
            None => {
                let winner = winners
                    .entry(whole_identity(&element.raw))
                    .or_insert((index, true));
                winner.1 &= element.is_in_island;
            }
        }
    }
    winners.into_values().collect()
}

pub fn deduplicate_head_elements(elements: Vec<HeadElement>) -> Vec<HeadElement> {
    let winners = find_winners(&elements);
    let elements = elements.into_iter().enumerate();
    elements
        .filter_map(|(index, element)| winners.contains_key(&index).then_some(element))
        .collect()
}

const HEAD_MARKER: &str = "data-frosh-head";

/// An app that wraps its pages in strings cannot render `Head` there, and
/// writes these templates in its place.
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

/// Puts `collected`, the elements of all `Head`s on the page, into its `<head>`.
pub fn inject_head_into_document(html: String, collected: Vec<HeadElement>) -> String {
    inject_head(html, collected, ["", ""]).html
}

pub struct PageHead {
    pub html: String,
    /// The elements of the application shell that the page replaced.
    pub replaced: String,
}

/// Does the same on a page that client navigation can leave, and encloses what
/// goes away with the page then in two comments.
// [spec:frosh:req:partials.page-head]
pub fn inject_page_head(html: String, collected: Vec<HeadElement>) -> PageHead {
    inject_head(html, collected, ["<!--frosh-head-->", "<!--/frosh-head-->"])
}

// [spec:frosh:req:ssr.head-dedup+1]
fn inject_head(html: String, collected: Vec<HeadElement>, [start, end]: [&str; 2]) -> PageHead {
    let mut replaced = String::new();
    let (page, mut elements_written) = match take_head_templates(&html) {
        Some(taken) => taken,
        None => (html, Vec::new()),
    };
    elements_written.extend(collected);
    if elements_written.is_empty() {
        return PageHead {
            html: page,
            replaced,
        };
    }

    let place = find_head_place(&page);
    let mut elements = split_head_elements(&page[place.inner.clone()]);
    let shell_count = elements.len();
    elements.extend(elements_written);
    let winners = find_winners(&elements);
    let mut edits = Edits::new(&page);
    let head = edits.replace(place.inner);
    if place.needs_element {
        head.push_str("<head>");
    }
    for (index, element) in elements.iter().enumerate() {
        if index == shell_count {
            head.push_str(start);
        }
        match winners.get(&index) {
            Some(is_in_island) => {
                // The browser takes the element away together with the island.
                if *is_in_island {
                    head.push_str("<!--frosh-island-head-->");
                }
                head.push_str(&element.raw);
            }
            None if index < shell_count && element.dedup_key.is_some() => {
                replaced.push_str(&element.raw);
            }
            None => {}
        }
    }
    head.push_str(end);
    if place.needs_element {
        head.push_str("</head>");
    }
    PageHead {
        html: edits.finish().unwrap_or(page),
        replaced,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;
    use serde_json::json;

    use super::{
        Head, HeadProps, PageHead, compute_head_dedup_key, deduplicate_head_elements,
        inject_head_into_document, inject_page_head, split_head_elements,
    };
    use crate::island::{collect_islands, render_element, render_island_boundary};

    // [spec:frosh:def:ssr.head-component/test]
    #[test]
    fn island_heads_leave_a_node_to_hydrate() -> Result<(), String> {
        struct Report {
            page: String,
        }

        fn produce() -> Report {
            fn content() -> Element {
                let title = Head(HeadProps {
                    children: rsx! { title { "Inbox (3)" } },
                });
                rsx! {
                    {title}
                    button { "Read" }
                }
            }
            let page = collect_islands(|| {
                let island = render_island_boundary("Inbox", None, None, json!({}), (), content);
                dioxus_ssr::render_element(rsx! { {island} Head { title { "Page" } } })
            });
            Report {
                page: inject_head_into_document(format!("<head></head>{}", page.html), page.head),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let expected = concat!(
                "<head><title>Page</title></head>",
                "<frosh-island data-frosh-island=\"Inbox\" data-frosh-id=\"0\" style=\"display:contents\">",
                "<template data-frosh-client-head=\"true\"><title>Inbox (3)</title></template>",
                "<button>Read</button>",
                "</frosh-island>",
            );
            if page != expected {
                return Err(format!("unexpected page: {page}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.head-dedup+1/test]
    #[test]
    fn head_elements_go_by_shared_names() -> Result<(), String> {
        const NAMES: &str = include_str!("../../../js/head_identity.json");

        struct Report {
            names: Vec<(String, Option<String>, Option<String>)>,
            quoted: Option<String>,
        }

        fn produce() -> Report {
            let names: Vec<(String, Option<String>)> = serde_json::from_str(NAMES).unwrap();
            let names = names.into_iter().map(|(html, name)| {
                let found = compute_head_dedup_key(&html);
                (html, name, found)
            });
            Report {
                names: names.collect(),
                quoted: compute_head_dedup_key("<meta name='A &#38;lt; &quot;B&quot; &'>"),
            }
        }

        fn assert_report(Report { names, quoted }: Report) -> Result<(), String> {
            for (html, name, found) in names {
                if name != found {
                    return Err(format!("expected {name:?} for {html}, got {found:?}"));
                }
            }
            if quoted.as_deref() != Some("meta:name:a &lt; \"b\" &") {
                return Err(format!("the browser reads another name: {quoted:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.head-dedup+1/test]
    // [spec:frosh:req:partials.page-head/test]
    #[test]
    fn page_head_marks_what_goes_away_again() -> Result<(), String> {
        struct Report {
            page: PageHead,
        }

        fn produce() -> Report {
            const SHELL: &str = concat!(
                "<head><title>Shell</title><link rel=\"stylesheet\" href=\"/a.css?x&amp;y\">",
                "<style>b {}</style><style>b {}</style></head>",
            );
            fn themed() -> Element {
                Head(HeadProps {
                    children: rsx! {
                        style { nonce: "n1", "i {{}}" }
                        style { "p {{}}" }
                        link { rel: "stylesheet", href: "/a.css?x&y" }
                    },
                })
            }
            let page = collect_islands(|| {
                let island = |name| render_island_boundary(name, None, None, json!({}), (), themed);
                let (first, second) = (island("A"), island("B"));
                dioxus_ssr::render_element(rsx! {
                    {first}
                    Head {
                        title { "Page" }
                        style { nonce: "n2", "p {{}}" }
                    }
                    {second}
                })
            });
            Report {
                page: inject_page_head(format!("{SHELL}{}", page.html), page.head),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let head = concat!(
                "<head><link rel=\"stylesheet\" href=\"/a.css?x&amp;y\"><style>b {}</style>",
                "<!--frosh-head--><!--frosh-island-head--><style nonce=\"n1\">i {}</style>",
                "<style>p {}</style><title>Page</title><!--/frosh-head--></head>",
            );
            if !page.html.starts_with(head) {
                return Err(format!("expected {head}\n     got {}", page.html));
            }
            if page.replaced != "<title>Shell</title>" {
                return Err(format!("the page replaced only a title: {}", page.replaced));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.head-dedup+1/test]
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

        let rendered = inject_head_into_document(html, Vec::new());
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
    // [spec:frosh:req:ssr.balanced-templates/test]
    #[test]
    fn head_elements_move_out_of_their_component() -> Result<(), String> {
        struct Report {
            page: String,
        }

        #[component]
        fn Seo() -> Element {
            rsx! {
                Head { meta { name: "description", content: "new" } }
            }
        }

        fn produce() -> Report {
            let page = collect_islands(|| {
                render_element(rsx! {
                    Head {
                        title { "New" }
                        Seo {}
                        noscript { dangerous_inner_html: "<template><i>n</i></template></template>" }
                    }
                    p { "x" }
                })
            });
            let shell = "<HEAD><TITLE>Old</TITLE><meta name=description content='a > b'></HEAD>";
            Report {
                page: inject_head_into_document(shell.to_owned() + &page.html, page.head),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let expected = concat!(
                "<HEAD><meta name=\"description\" content=\"new\"/><title>New</title>",
                "<noscript><template><i>n</i></template></noscript></HEAD><p>x</p>",
            );
            if page != expected {
                return Err(format!("expected {expected}\n     got {page}"));
            }
            Ok(())
        }

        assert_report(produce())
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
                .map(|(page, expected)| {
                    (
                        inject_head_into_document(page.to_owned(), Vec::new()),
                        expected,
                    )
                })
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
                (inject_head_into_document(page, Vec::new()), expected)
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
