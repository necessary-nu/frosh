# `<Head>` Management

Use the `<Head>` component anywhere in a page, layout, or island to inject tags (`<title>`, `<meta>`, `<link>`, `<style>`, `<script>`) into the document's `<head>`.

## Server-Side `<Head>`

```rust
// src/routes/article.rs
use frosh::prelude::*;

use crate::state::AppState;

pub async fn page(ctx: Context<AppState>) -> Element {
    let css = ctx.asset("/styles.css");
    rsx! {
        Head {
            title { "Article Title | My Site" }
            meta { name: "description", content: "Detailed article summary" }
            meta { property: "og:title", content: "Article Title" }
            link { rel: "canonical", href: "https://example.com/articles/1" }
            link { rel: "stylesheet", href: "{css}" }
        }
        article {
            h1 { "Article Title" }
        }
    }
}
```

## Deduplication Rules

When `_app.rs`, layouts, and pages all emit `<Head>` tags, **later (innermost) tags override earlier ones** according to standard HTML deduplication keys:

- `<title>` — Last `<title>` wins
- `<meta name="...">` — Deduplicated by `name` (case-insensitive)
- `<meta property="...">` — Deduplicated by `property` (e.g. Open Graph tags)
- `<meta http-equiv="...">` — Deduplicated by `http-equiv`, except for content security policies, which all apply
- `<link rel="canonical">` — Last canonical link wins
- Any element with an `id` — Deduplicated by `id`
- Any element with a `data-frosh-key` attribute — Deduplicated by its value

All other `<Head>` tags (such as multiple stylesheets or preload hints) are preserved in order. If several of them are equal, only the first is kept, so a page and its components can each ask for the same stylesheet.

Use `data-frosh-key` to let one stylesheet or script replace another:

```rust,rsx
Head {
    link { "data-frosh-key": "theme", rel: "stylesheet", href: "/dark.css" }
}
```

Dioxus's own `key:` is for lists. It never reaches the HTML, so it does not deduplicate anything here.

The tags go into the page's own `<head>`. If the page has none, Frosh adds one after the `<html>` tag.

### What a Head Can Hold

A browser keeps `<title>`, `<meta>`, `<link>`, `<style>`, `<script>`, `<base>`, `<template>` and `<noscript>` in the head. At any other element, such as a `<div>` or an `<img>`, it ends the head, and the tags after it would land in the body, where a search engine ignores a canonical link. So the server leaves such an element out of the page and logs an error that names it. Text directly in a `<Head>` would do the same, and is left out and logged too. Move both into the page's own markup.

The `<head>` in your `_app.rs` is yours, so Frosh leaves no element out of it. It logs the same kind of error, and moves the element behind the rest of the head if the page also has a `<Head>`. A browser shows it at the top of the page then, and all head tags still count. Move it into the `<body>` yourself, above all if a script in your head looks for it: that script now runs before the element is there.

## Client-Side `<Head>` in Islands & Partials

- **Partials:** A client navigation applies the same deduplication rules to `document.head`, and takes the tags of the earlier page's `<Head>`s out again. See [What Happens to `<head>`](partials.md#what-happens-to-head).
- **Rust islands:** `<Head>` can also be rendered inside an `#[island]`. The server puts its tags in the page's head, and in the browser `document.head` follows every change. When the island stops rendering the `<Head>`, or goes away itself, its tags are removed and the ones they replaced return. Tags that the page or another island has too stay, and so do the tags of an island that stays on the page across a navigation. A `<title>` that came with the page stays until another replaces it.

## CSP Nonces

When [CSP middleware](../advanced/security.md#content-security-policy-csp) is enabled with `{nonce}`, Frosh automatically attaches the per-request `nonce="..."` attribute to framework boot scripts and exposes `ctx.csp_nonce()` for any custom inline `<script>` tags you place inside `<Head>`. The nonce also works for [scripts that arrive by a client navigation](partials.md#scripts-in-head).
