use std::collections::HashMap;
use std::fmt;

use dioxus::prelude::Element;
use markdawn::{
    DioxusOptions, Emission, Highlighter, HtmlAdapter, HtmlFilter, Node, Parser, Renderer,
    StreamItem, VecSink,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug)]
pub enum MarkdownError {
    Frontmatter(String),
    Parse(String),
    Highlight(String),
    Render(String),
}

impl fmt::Display for MarkdownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frontmatter(msg) => write!(f, "frontmatter error: {msg}"),
            Self::Parse(msg) => write!(f, "markdown parse error: {msg}"),
            Self::Highlight(msg) => write!(f, "syntax highlight error: {msg}"),
            Self::Render(msg) => write!(f, "markdown render error: {msg}"),
        }
    }
}

impl std::error::Error for MarkdownError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TocEntry {
    pub id: String,
    pub level: u8,
    pub text: String,
    pub children: Vec<TocEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkdownOptions {
    pub dioxus: DioxusOptions,
    pub highlight: bool,
    pub allow_raw_html: bool,
    pub heading_ids: bool,
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self {
            dioxus: DioxusOptions::all(),
            highlight: true,
            allow_raw_html: false,
            heading_ids: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMarkdown<F = serde_json::Value> {
    pub frontmatter: F,
    pub body: String,
    pub html: String,
    pub toc: Vec<TocEntry>,
}

// [spec:frosh:req:ssr.markdown]
pub fn split_frontmatter(source: &str) -> (Option<&str>, &str) {
    let rest = if let Some(r) = source.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = source.strip_prefix("---\n") {
        r
    } else {
        return (None, source);
    };

    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            let yaml = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return (Some(yaml), body);
        }
        offset += line.len();
    }
    if rest[offset..].trim_end_matches(['\r', '\n']) == "---" {
        return (Some(&rest[..offset]), "");
    }
    (None, source)
}

// [spec:frosh:req:ssr.markdown]
pub fn parse_frontmatter<T: DeserializeOwned>(source: &str) -> Result<(T, &str), MarkdownError> {
    let (yaml, body) = split_frontmatter(source);
    let raw = yaml.unwrap_or("{}");
    let parsed: T =
        serde_yaml::from_str(raw).map_err(|err| MarkdownError::Frontmatter(err.to_string()))?;
    Ok((parsed, body))
}

// [spec:frosh:req:ssr.markdown]
pub fn slugify_heading(text: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;

    for ch in text.chars() {
        let folded: Option<&str> = match ch {
            'ø' | 'Ø' => Some("o"),
            'æ' | 'Æ' => Some("ae"),
            'đ' | 'Đ' => Some("d"),
            'ŧ' | 'Ŧ' => Some("t"),
            'ŋ' | 'Ŋ' => Some("n"),
            'ß' => Some("ss"),
            _ => None,
        };
        if let Some(rep) = folded {
            slug.push_str(rep);
            prev_dash = false;
            continue;
        }
        for decomposed in ch.nfd() {
            if ('\u{0300}'..='\u{036f}').contains(&decomposed) {
                continue;
            }
            let lower = decomposed.to_ascii_lowercase();
            if lower.is_ascii_alphanumeric() {
                slug.push(lower);
                prev_dash = false;
            } else if !prev_dash {
                slug.push('-');
                prev_dash = true;
            }
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "section".to_owned()
    } else {
        slug
    }
}

fn next_unique_slug(base: &str, seen: &mut HashMap<String, usize>) -> String {
    let count = seen.entry(base.to_owned()).or_insert(0);
    *count += 1;
    if *count == 1 {
        base.to_owned()
    } else {
        format!("{base}-{count}")
    }
}

fn build_parser(options: DioxusOptions) -> Parser<()> {
    let mut builder = Parser::<()>::builder();
    if options.gfm {
        builder = builder.with_gfm();
    }
    if options.math {
        builder = builder.with_math();
    }
    if options.alerts {
        builder = builder.with_alerts();
    }
    if options.highlights {
        builder = builder.with_highlights();
    }
    if options.definition_lists {
        builder = builder.with_definition_lists();
    }
    builder.build()
}

fn parse_final_blocks(
    source: &str,
    options: DioxusOptions,
) -> Result<Vec<Emission<Node<()>>>, MarkdownError> {
    let mut parser = build_parser(options);
    let mut sink = VecSink::new();
    parser
        .push_str(source, &mut sink)
        .map_err(|err| MarkdownError::Parse(err.to_string()))?;
    parser
        .finish(&mut sink)
        .map_err(|err| MarkdownError::Parse(err.to_string()))?;

    let mut order: Vec<u64> = Vec::new();
    let mut by_id: HashMap<u64, Emission<Node<()>>> = HashMap::new();
    for item in sink.into_items() {
        match item {
            StreamItem::Upsert(emission) => {
                if !by_id.contains_key(&emission.id) {
                    order.push(emission.id);
                }
                by_id.insert(emission.id, emission);
            }
            StreamItem::Delete { id } => {
                by_id.remove(&id);
            }
        }
    }

    Ok(order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect())
}

fn extract_node_text<Ext>(node: &Node<Ext>, out: &mut String) {
    match node {
        Node::Text { text, .. } => out.push_str(text),
        Node::CodeSpan { code, .. } => out.push_str(code),
        Node::Image { alt, .. } => out.push_str(alt),
        Node::SoftBreak { .. } | Node::HardBreak { .. } => out.push(' '),
        Node::Emphasis { children, .. }
        | Node::Strong { children, .. }
        | Node::Strikethrough { children, .. }
        | Node::Subscript { children, .. }
        | Node::Superscript { children, .. }
        | Node::Highlight { children, .. }
        | Node::Link { children, .. }
        | Node::Paragraph { children, .. }
        | Node::Heading { children, .. } => {
            for child in children {
                extract_node_text(child, out);
            }
        }
        _ => {}
    }
}

fn collect_flat_headings<Ext>(
    nodes: &[Node<Ext>],
    out: &mut Vec<(u8, String, String)>,
    seen: &mut HashMap<String, usize>,
) {
    for node in nodes {
        if let Node::Heading {
            level, children, ..
        } = node
        {
            let mut text = String::new();
            for child in children {
                extract_node_text(child, &mut text);
            }
            let trimmed = text.trim().to_owned();
            let base = slugify_heading(&trimmed);
            let id = next_unique_slug(&base, seen);
            out.push((*level, id, trimmed));
        }
    }
}

fn nest_toc(flat: Vec<(u8, String, String)>) -> Vec<TocEntry> {
    let mut roots: Vec<TocEntry> = Vec::new();
    let mut stack: Vec<TocEntry> = Vec::new();

    for (level, id, text) in flat {
        let entry = TocEntry {
            id,
            level,
            text,
            children: Vec::new(),
        };
        while stack.last().is_some_and(|top| top.level >= level) {
            let Some(finished) = stack.pop() else {
                break;
            };
            if let Some(parent) = stack.last_mut() {
                parent.children.push(finished);
            } else {
                roots.push(finished);
            }
        }
        stack.push(entry);
    }

    while let Some(finished) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    roots
}

fn inject_heading_id(html: String, level: u8, id: &str) -> String {
    let open = format!("<h{level}>");
    if let Some(pos) = html.find(&open) {
        let mut out = String::with_capacity(html.len() + id.len() + 6);
        out.push_str(&html[..pos]);
        out.push_str(&format!("<h{level} id=\"{id}\">"));
        out.push_str(&html[pos + open.len()..]);
        out
    } else {
        html
    }
}

// [spec:frosh:req:ssr.markdown]
pub fn extract_toc(source: &str, options: &MarkdownOptions) -> Vec<TocEntry> {
    let Ok(blocks) = parse_final_blocks(source, options.dioxus) else {
        return Vec::new();
    };
    let nodes: Vec<Node<()>> = blocks.into_iter().map(|e| e.node).collect();
    let mut seen = HashMap::new();
    let mut flat = Vec::new();
    collect_flat_headings(&nodes, &mut flat, &mut seen);
    nest_toc(flat)
}

// [spec:frosh:req:ssr.markdown]
pub fn render_markdown_html(
    source: &str,
    options: &MarkdownOptions,
) -> Result<String, MarkdownError> {
    let (html, _) = render_html_and_toc(source, options)?;
    Ok(html)
}

fn node_has_highlighted_code_block<Ext>(node: &Node<Ext>) -> bool {
    if let Node::CodeBlock {
        info: Some(info), ..
    } = node
        && !info.trim().is_empty()
    {
        return true;
    }
    let mut found = false;
    node.for_each_child(|child| {
        if !found && node_has_highlighted_code_block(child) {
            found = true;
        }
    });
    found
}

fn source_has_fenced_code_with_lang(source: &str) -> bool {
    for line in source.lines() {
        let trimmed = line.trim_start();
        let fence_rest = if let Some(rest) = trimmed.strip_prefix("```") {
            Some(rest.trim_start_matches('`'))
        } else {
            trimmed
                .strip_prefix("~~~")
                .map(|rest| rest.trim_start_matches('~'))
        };
        if let Some(info) = fence_rest
            && !info.trim().is_empty()
        {
            return true;
        }
    }
    false
}

fn render_html_and_toc(
    source: &str,
    options: &MarkdownOptions,
) -> Result<(String, Vec<TocEntry>), MarkdownError> {
    let blocks = parse_final_blocks(source, options.dioxus)?;

    let filter = if options.allow_raw_html {
        HtmlFilter::unrestricted()
    } else {
        HtmlFilter::safe()
    };
    let mut adapter = HtmlAdapter::new().with_html_filter(filter);
    if options.highlight
        && blocks
            .iter()
            .any(|e| node_has_highlighted_code_block(&e.node))
    {
        let highlighter =
            Highlighter::new().map_err(|err| MarkdownError::Highlight(err.to_string()))?;
        adapter = adapter.with_highlighter(highlighter);
    }

    let mut seen = HashMap::new();
    let mut flat_headings = Vec::new();
    let mut html_out = String::with_capacity(source.len());

    for emission in blocks {
        let heading_meta = if let Node::Heading {
            level,
            ref children,
            ..
        } = emission.node
        {
            let mut text = String::new();
            for child in children {
                extract_node_text(child, &mut text);
            }
            let trimmed = text.trim().to_owned();
            let base = slugify_heading(&trimmed);
            let id = next_unique_slug(&base, &mut seen);
            flat_headings.push((level, id.clone(), trimmed));
            Some((level, id))
        } else {
            None
        };

        let rendered = adapter
            .render(StreamItem::Upsert(Emission {
                id: emission.id,
                provisional: false,
                node: emission.node,
            }))
            .map_err(|err| MarkdownError::Render(err.to_string()))?;

        if let StreamItem::Upsert(chunk) = rendered {
            let snippet = match (options.heading_ids, heading_meta) {
                (true, Some((level, id))) => inject_heading_id(chunk.node, level, &id),
                _ => chunk.node,
            };
            html_out.push_str(&snippet);
        }
    }

    Ok((html_out, nest_toc(flat_headings)))
}

// [spec:frosh:req:ssr.markdown]
pub fn render_markdown_element(
    source: &str,
    options: &MarkdownOptions,
) -> Result<Element, MarkdownError> {
    let filter = if options.allow_raw_html {
        HtmlFilter::unrestricted()
    } else {
        HtmlFilter::safe()
    };
    let mut renderer = Renderer::default()
        .with_options(options.dioxus)
        .with_html_filter(filter);
    if options.highlight && source_has_fenced_code_with_lang(source) {
        let highlighter =
            Highlighter::new().map_err(|err| MarkdownError::Highlight(err.to_string()))?;
        renderer = renderer.with_highlighter(highlighter);
    }
    Ok(renderer.render(source))
}

// [spec:frosh:req:ssr.markdown]
pub fn parse_markdown<F: DeserializeOwned>(
    source: &str,
    options: &MarkdownOptions,
) -> Result<ParsedMarkdown<F>, MarkdownError> {
    let (frontmatter, body) = parse_frontmatter::<F>(source)?;
    let (html, toc) = render_html_and_toc(body, options)?;
    Ok(ParsedMarkdown {
        frontmatter,
        body: body.to_owned(),
        html,
        toc,
    })
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;
    use serde::Deserialize;

    use super::{
        MarkdownOptions, extract_toc, parse_markdown, render_markdown_element,
        render_markdown_html, slugify_heading,
    };
    use crate::App;

    // [spec:frosh:req:ssr.markdown.optional/test]
    #[test]
    fn markdown_dependencies_come_only_with_the_feature() {
        let server = include_str!("../Cargo.toml");
        assert!(server.contains(r#"default = ["markdown"]"#));
        for dependency in [
            "markdawn",
            "ntreesitter-catalog",
            "serde_yaml",
            "unicode-normalization",
        ] {
            assert!(
                server.contains(&format!(
                    "{dependency} = {{ workspace = true, optional = true }}"
                )),
                "{dependency} must be optional"
            );
            assert!(server.contains(&format!("\"dep:{dependency}\"")));
        }
        let umbrella = include_str!("../../frosh/Cargo.toml");
        assert!(umbrella.contains(r#"markdown = ["frosh-server/markdown"]"#));
        let workspace = include_str!("../../../Cargo.toml");
        assert!(workspace.contains(
            r#"frosh-server = { path = "crates/frosh-server", default-features = false }"#
        ));
    }

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct DocMeta {
        id: String,
        title: String,
        author: Option<String>,
    }

    // [spec:frosh:req:ssr.markdown/test]
    #[tokio::test]
    async fn markdawn_parses_frontmatter_toc_and_highlights_code() {
        assert_eq!(
            slugify_heading("Stemmer og talesyntese"),
            "stemmer-og-talesyntese"
        );
        assert_eq!(
            slugify_heading("Nå snakker lulesamisk!"),
            "na-snakker-lulesamisk"
        );
        assert_eq!(slugify_heading("Sørsamisk & ÆØÅ"), "sorsamisk-aeoa");

        let doc = r#"---
id: tts
title: Stemmer og talesyntese
author: Divvun
---

# Stemmer og talesyntese

## Installering

### Installering

```rust
fn main() {
    let greeting = "Bures!";
    println!("{greeting}");
}
```
"#;

        let opts = MarkdownOptions::default();
        let parsed = parse_markdown::<DocMeta>(doc, &opts).unwrap();
        assert_eq!(
            parsed.frontmatter,
            DocMeta {
                id: "tts".to_owned(),
                title: "Stemmer og talesyntese".to_owned(),
                author: Some("Divvun".to_owned()),
            }
        );

        assert_eq!(parsed.toc.len(), 1);
        assert_eq!(parsed.toc[0].id, "stemmer-og-talesyntese");
        assert_eq!(parsed.toc[0].children.len(), 1);
        assert_eq!(parsed.toc[0].children[0].id, "installering");
        assert_eq!(parsed.toc[0].children[0].children.len(), 1);
        assert_eq!(parsed.toc[0].children[0].children[0].id, "installering-2");

        assert_eq!(extract_toc(&parsed.body, &opts), parsed.toc);
        assert!(parsed.html.contains("<h1 id=\"stemmer-og-talesyntese\">"));
        assert!(parsed.html.contains("<h2 id=\"installering\">"));
        assert!(parsed.html.contains("<h3 id=\"installering-2\">"));
        assert!(parsed.html.contains("language-rust"));
        assert!(
            parsed.html.contains("<a-"),
            "expected ntreesitter highlight custom elements, got: {}",
            parsed.html
        );

        let plain_html = render_markdown_html(
            "**bold**",
            &MarkdownOptions {
                highlight: false,
                ..MarkdownOptions::default()
            },
        )
        .unwrap();
        assert!(plain_html.contains("<strong>bold</strong>"));

        let body_clone = parsed.body.clone();
        let client = App::<()>::new()
            .get("/doc", move |ctx| {
                let src = body_clone.clone();
                async move {
                    let md = render_markdown_element(&src, &MarkdownOptions::default()).unwrap();
                    ctx.render(rsx! {
                        article { class: "doc", {md} }
                    })
                }
            })
            .test_client();

        let resp = client.get("/doc").send().await;
        resp.assert_status_is_ok();
        let rendered = resp.0.into_body().into_string().await.unwrap();
        assert!(rendered.contains("<article class=\"doc\">"));
        assert!(rendered.contains("Stemmer og talesyntese"));
        assert!(rendered.contains("Bures!"));
        assert!(
            rendered.contains("<a-"),
            "expected ntreesitter highlight custom elements in Dioxus SSR, got: {rendered}"
        );
    }

    #[test]
    fn nest_toc_handles_decreasing_heading_levels() -> Result<(), String> {
        struct Report {
            root_count: usize,
            first_children: usize,
            second_root_id: String,
        }

        fn produce() -> Report {
            let nested = super::nest_toc(vec![
                (1, "a".to_owned(), "A".to_owned()),
                (3, "b".to_owned(), "B".to_owned()),
                (2, "c".to_owned(), "C".to_owned()),
                (1, "d".to_owned(), "D".to_owned()),
            ]);
            Report {
                root_count: nested.len(),
                first_children: nested.first().map(|r| r.children.len()).unwrap_or(0),
                second_root_id: nested.get(1).map(|r| r.id.clone()).unwrap_or_default(),
            }
        }

        fn assert_report(
            Report {
                root_count,
                first_children,
                second_root_id,
            }: Report,
        ) -> Result<(), String> {
            if root_count != 2 {
                return Err(format!("expected 2 top-level headings, got {root_count}"));
            }
            if first_children != 2 {
                return Err(format!(
                    "expected 2 children under first h1, got {first_children}"
                ));
            }
            if second_root_id != "d" {
                return Err(format!("expected second root id d, got {second_root_id}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
