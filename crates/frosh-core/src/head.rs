use std::any::Any;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use dioxus::prelude::*;

use crate::html_scan::{Edits, Tag, Token, Tokens};

/// Puts the elements of a mounted `Head` in the document's head.
/// `frosh-client` (and `frosh-test`) provides it in the root context of every island.
pub trait HeadHost {
    /// Takes `container` out of the page and keeps the document's head in step
    /// with its children until the returned value is dropped. The first change
    /// to the container has to be the one that fills it.
    fn attach(&self, container: &MountedData) -> Option<Box<dyn Any>>;
}

fn render_client_head(children: Element) -> Element {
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

// [spec:frosh:def:ssr.head-component]
#[component]
pub fn Head(children: Element) -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if crate::signal_hub::has_live_signals()
            && try_consume_context::<Rc<dyn HeadHost>>().is_some()
        {
            return render_client_head(children);
        }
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
        render_client_head(children)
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
/// `js/page_head.js` and `head_key` in `frosh-client` give the same ones.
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

enum PartKind<'a> {
    Comment,
    Element(Tag<'a>),
    Text,
}

/// What stands at the top level of a head, besides space.
struct HeadPart<'a> {
    kind: PartKind<'a>,
    raw: &'a str,
}

/// The text in what `Tokens` passes over. A browser also finds comments there,
/// such as `<?xml?>`.
fn find_text(mut passed: &str) -> Option<&str> {
    let is_space = |char: char| char.is_ascii_whitespace();
    loop {
        passed = passed.trim_matches(is_space);
        if !["<!", "<?", "</"]
            .iter()
            .any(|start| passed.starts_with(start))
        {
            return (!passed.is_empty()).then_some(passed);
        }
        passed = passed.split_once('>')?.1;
    }
}

/// An element that is never closed runs to the end of `fragment`, as it would in
/// a browser.
// [spec:frosh:req:ssr.html-scanning]
fn split_head(fragment: &str) -> Vec<HeadPart<'_>> {
    let as_text = |raw| HeadPart {
        kind: PartKind::Text,
        raw,
    };
    let mut parts = Vec::new();
    let mut tokens = Tokens::new(fragment);
    let mut read = 0;
    while let Some(token) = tokens.next() {
        let span = match &token {
            Token::Open(tag) if !tag.is_empty => {
                let close = tokens.close_of(*tag);
                tag.start..close.map_or(fragment.len(), |close| close.end)
            }
            Token::Open(tag) | Token::Close(tag) => tag.start..tag.end,
            Token::Comment { span, .. } => span.clone(),
            Token::Doctype { end } => read..*end,
        };
        parts.extend(find_text(&fragment[read..span.start]).map(as_text));
        read = span.end;
        let kind = match token {
            Token::Open(tag) => PartKind::Element(tag),
            Token::Comment { .. } => PartKind::Comment,
            Token::Close(_) | Token::Doctype { .. } => continue,
        };
        let raw = &fragment[span];
        parts.push(HeadPart { kind, raw });
    }
    parts.extend(find_text(&fragment[read..]).map(as_text));
    parts
}

impl HeadElement {
    fn new(raw: &str, is_in_island: bool) -> Self {
        Self {
            raw: raw.to_owned(),
            dedup_key: compute_head_dedup_key(raw),
            is_in_island,
        }
    }
}

/// The elements at the top level of `fragment`.
pub fn split_head_elements(fragment: &str) -> Vec<HeadElement> {
    let parts = split_head(fragment).into_iter();
    let elements = parts.filter(|part| matches!(part.kind, PartKind::Element(_)));
    elements
        .map(|part| HeadElement::new(part.raw, false))
        .collect()
}

/// What the parser of a browser keeps in a head. It ends the head at any other
/// element, and the rest of the head lands in the body.
const HEAD_ELEMENTS: [&str; 11] = [
    "base", "basefont", "bgsound", "link", "meta", "noframes", "noscript", "script", "style",
    "template", "title",
];

impl HeadPart<'_> {
    fn is_kept(&self) -> bool {
        match &self.kind {
            PartKind::Comment => true,
            PartKind::Element(tag) => HEAD_ELEMENTS.iter().any(|name| tag.is(name)),
            PartKind::Text => false,
        }
    }
}

/// The most characters of an app's text that go to the log.
#[cfg(not(target_arch = "wasm32"))]
const LONGEST_QUOTE: usize = 40;

/// The elements that a `Head` with `content` adds to the page.
// [spec:frosh:req:ssr.head-contents+1]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn collect_head(content: &str, is_in_island: bool) -> Vec<HeadElement> {
    let mut elements = Vec::new();
    for part in split_head(content) {
        match &part.kind {
            PartKind::Comment => {}
            PartKind::Element(_) if part.is_kept() => {
                elements.push(HeadElement::new(part.raw, is_in_island));
            }
            PartKind::Element(tag) => tracing::error!(
                target: "frosh::head",
                "a <head> cannot hold <{}>, so the page goes without this element of a Head",
                tag.name
            ),
            PartKind::Text => {
                let text = decode_attr(part.raw);
                let quote: String = text.chars().take(LONGEST_QUOTE).collect();
                let more = if quote.len() < text.len() { "..." } else { "" };
                tracing::error!(
                    target: "frosh::head",
                    "a <head> cannot hold text, so the page goes without this of a Head: \
                     {quote:?}{more}"
                );
            }
        }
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

/// Says what in the `<head>` that the app wrote itself makes a browser end it.
#[cfg(not(target_arch = "wasm32"))]
fn report_misplaced(parts: &[HeadPart<'_>]) {
    for part in parts {
        let what = match &part.kind {
            PartKind::Element(tag) => format!("<{}>", tag.name),
            PartKind::Comment | PartKind::Text => "text".to_owned(),
        };
        tracing::error!(
            target: "frosh::head",
            "the app's own <head> cannot hold {what}, at which a browser ends it"
        );
    }
}

/// What the app misplaced in its head goes behind the rest. There the browser
/// ends the head once everything else is in it, and shows the element where it
/// would have anyway, at the start of the body.
// [spec:frosh:req:ssr.head-dedup+1]
// [spec:frosh:req:ssr.shell-head+1]
fn inject_head(page: String, collected: Vec<HeadElement>, [start, end]: [&str; 2]) -> PageHead {
    let mut replaced = String::new();
    let place = find_head_place(&page);
    let parts = split_head(&page[place.inner.clone()]).into_iter();
    let (kept, misplaced): (Vec<_>, Vec<_>) = parts.partition(HeadPart::is_kept);
    #[cfg(not(target_arch = "wasm32"))]
    report_misplaced(&misplaced);
    if collected.is_empty() {
        return PageHead {
            html: page,
            replaced,
        };
    }

    let mut elements = Vec::new();
    // Each with the number of elements that come before it.
    let mut comments = Vec::new();
    for part in kept {
        match part.kind {
            PartKind::Comment => comments.push((elements.len(), part.raw)),
            _ => elements.push(HeadElement::new(part.raw, false)),
        }
    }
    let shell_count = elements.len();
    elements.extend(collected);
    let mut comments = comments.into_iter().peekable();
    let winners = find_winners(&elements);
    let mut edits = Edits::new(&page);
    let head = edits.replace(place.inner);
    if place.needs_element {
        head.push_str("<head>");
    }
    for (index, element) in elements.iter().enumerate() {
        while let Some((_, comment)) = comments.next_if(|(before, _)| *before <= index) {
            head.push_str(comment);
        }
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
    for part in misplaced {
        if let PartKind::Element(_) = part.kind {
            head.push_str(part.raw);
        }
    }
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

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn only_elements_of_a_head_are_split_off() -> Result<(), String> {
        struct Report {
            elements: Vec<String>,
        }

        fn produce() -> Report {
            let head = "<!-- <meta name=a> --><title>b</title> c <link rel=d></p><!-- e -->";
            let elements = split_head_elements(head).into_iter();
            Report {
                elements: elements.map(|element| element.raw).collect(),
            }
        }

        fn assert_report(Report { elements }: Report) -> Result<(), String> {
            if elements != ["<title>b</title>", "<link rel=d>"] {
                return Err(format!("the head has two elements, not {elements:?}"));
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
            "</head><body><main><h1>Hello</h1></main></body></html>"
        )
        .to_owned();
        let collected = concat!(
            "<title>Layout Title</title>",
            "<meta property=\"og:title\" content=\"Layout OG\"/>",
            "<script data-frosh-key=\"analytics\" src=\"/a1.js\"></script>",
            "<title>Page Title</title>",
            "<meta name=\"description\" content=\"page\"/>",
            "<meta property=\"og:title\" content=\"Page OG\"/>",
            "<link rel=\"canonical\" href=\"https://a.example/new\"/>",
            "<meta id=\"theme\" content=\"dark\"/>",
            "<script data-frosh-key=\"analytics\" src=\"/a2.js\"></script>",
        );

        let rendered = inject_head_into_document(html, split_head_elements(collected));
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

    // [spec:frosh:req:ssr.head-placement/test]
    #[test]
    fn head_tags_land_inside_any_document() -> Result<(), String> {
        struct Report {
            pages: Vec<(String, &'static str)>,
        }

        fn produce() -> Report {
            let pages = [
                (
                    "<!doctype html><html lang=en><body><header>H</header></body></html>",
                    "<!doctype html><html lang=en><head><title>T</title></head><body><header>H</header></body></html>",
                ),
                (
                    "<!doctype html><header>H</header>",
                    "<!doctype html><title>T</title><header>H</header>",
                ),
                (
                    "<header>H</header>",
                    "<title>T</title><header>H</header>",
                ),
                (
                    "<html><head><title>Old</title><body></body></html>",
                    "<html><head><title>T</title><body></body></html>",
                ),
                (
                    "<html><head><i></html>",
                    "<html><head><title>T</title><i></html>",
                ),
            ]
            .map(|(page, expected)| {
                let title = split_head_elements("<title>T</title>");
                (inject_head_into_document(page.to_owned(), title), expected)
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
