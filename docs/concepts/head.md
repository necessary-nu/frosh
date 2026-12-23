# `<Head>` Management

Use the `<Head>` component anywhere in a page, layout, or island to inject tags (`<title>`, `<meta>`, `<link>`, `<style>`, `<script>`) into the document's `<head>`.

## Server-Side `<Head>`

```rust
use frosh::prelude::*;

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
- `<meta http-equiv="...">` — Deduplicated by `http-equiv`
- `<link rel="canonical">` — Last canonical link wins
- Any element with a matching `key` attribute — Deduplicated by `key`

All other `<Head>` tags (such as multiple stylesheets or preload hints) are preserved in order.

The tags go into the page's own `<head>`. If the page has none, Frosh adds one after the `<html>` tag.

## Client-Side `<Head>` in Islands & Partials

- **Partials:** When a `<Partial>` navigation returns new `<Head>` elements, the client runtime applies the exact same deduplication rules to `document.head` live.
- **Rust islands:** `<Head>` can also be rendered inside an `#[island]`. The server puts its tags in the page's head, and in the browser `document.head` follows every change. When the island stops rendering the `<Head>`, or goes away itself, its tags are removed and the ones they replaced return. A `<title>` that came with the page stays until another replaces it.

## CSP Nonces

When [CSP middleware](../advanced/security.md#content-security-policy-csp) is enabled with `{nonce}`, Frosh automatically attaches the per-request `nonce="..."` attribute to framework boot scripts and exposes `ctx.csp_nonce()` for any custom inline `<script>` tags you place inside `<Head>`.
