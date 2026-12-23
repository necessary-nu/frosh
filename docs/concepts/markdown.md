# Markdown & Syntax Highlighting

Frosh includes first-class Markdown rendering powered by `markdawn` and `ntreesitter`, supporting YAML frontmatter, automatic heading IDs, nested table-of-contents extraction, and syntax-highlighted code blocks.

## Parsing Frontmatter & Rendering to HTML

Define a `serde::Deserialize` struct for your YAML frontmatter and call `parse_markdown`:

```rust
use frosh::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct PostFrontmatter {
    title: String,
    date: String,
    #[serde(default)]
    description: Option<String>,
}

pub fn load_post(raw_markdown: &str) -> Result<ParsedMarkdown<PostFrontmatter>, MarkdownError> {
    parse_markdown::<PostFrontmatter>(raw_markdown, &MarkdownOptions::default())
}
```

`ParsedMarkdown<F>` returns:

- `frontmatter: F` — Deserialized YAML frontmatter
- `body: String` — Raw Markdown body without frontmatter
- `html: String` — Rendered HTML with heading IDs and syntax-highlighted code blocks
- `toc: Vec<TocEntry>` — Nested heading tree (`id`, `level`, `text`, `children`)

Frontmatter longer than 64 KiB, or nested more than 32 levels deep, returns `MarkdownError::Frontmatter`, as does YAML whose aliases expand into more than 65,536 values or 1 MiB of text. If your own documents need more, take the YAML from `split_frontmatter` and parse it with a YAML crate of your choice. The Markdown body has no size limit, so cap uploads from untrusted authors before you render them.

Render the HTML and TOC in a route:

```rust
pub async fn page(ctx: Context<AppState>) -> Element {
    let post = ctx.state().post.as_ref().unwrap();
    rsx! {
        Head { title { "{post.frontmatter.title}" } }
        aside { class: "toc",
            ul {
                for entry in &post.toc {
                    li { key: "{entry.id}",
                        a { href: "#{entry.id}", "{entry.text}" }
                    }
                }
            }
        }
        article { dangerous_inner_html: "{post.html}" }
    }
}
```

## Rendering Directly to a Dioxus `Element`

If you want Dioxus RSX nodes instead of an HTML string, use `render_markdown_element`:

```rust
let content: Element = render_markdown_element(markdown_body, &MarkdownOptions::default())?;
```

## Options (`MarkdownOptions`)

```rust
let opts = MarkdownOptions {
    dioxus: markdawn::DioxusOptions::all(),
    highlight: true,       // Syntax highlight fenced code blocks via ntreesitter
    allow_raw_html: false, // Set true to allow trusted inline HTML in Markdown
    heading_ids: true,     // Generate Unicode-friendly slug IDs on headings
};
```

The first highlighted code block after the server starts compiles every grammar, and later ones reuse them. In a release build that takes about a third of a second, or a few seconds with `frosh-server`'s `markdown-all-languages` feature. To spare the first visitor that wait, compile them in the background when your app starts:

```rust
tokio::task::spawn_blocking(|| {
    let _ = frosh::markdawn::Highlighter::new();
});
```

## Helper Utilities

- `split_frontmatter(src)` → `(Option<&str>, &str)` — Splits YAML frontmatter without parsing it.
- `parse_frontmatter::<T>(src)` → `Result<(T, &str), MarkdownError>` — Parses YAML frontmatter only.
- `render_markdown_html(body, &opts)` → `Result<String, MarkdownError>` — Renders Markdown body directly to HTML.
- `extract_toc(body)` → `Vec<TocEntry>` — Builds a nested table of contents from Markdown headings.
- `slugify_heading(text)` → `String` — Generates deterministic URL-safe heading IDs (with Nordic/Unicode transliteration such as `ø` → `o`, `æ` → `ae`, `đ` → `d`, `ß` → `ss`).
