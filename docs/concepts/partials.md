# Partials & Client Navigation

Partials let you update specific regions of a page from server-rendered HTML without a full browser reload — keeping surrounding DOM and island state intact, just like Fresh 2.

## Defining a `<Partial>`

Wrap any server-rendered region in `<Partial name: "...", mode: ...>`:

```rust
use frosh::prelude::*;

rsx! {
    section { id: "feed-box",
        Partial { name: "feed", mode: PartialMode::Replace,
            p { "Latest items..." }
        }
    }
}
```

### Partial Modes (`PartialMode`)

| Mode | Behavior |
| --- | --- |
| `PartialMode::Replace` *(default)* | Replaces the inner contents of the matching partial slot |
| `PartialMode::Append` | Appends new server-rendered nodes to the end of the slot |
| `PartialMode::Prepend` | Prepends new server-rendered nodes to the start of the slot |

## Enabling Client-Side Navigation

Opt into partial navigation on any ancestor element (or individual link/form) using Fresh's attributes:

- **`f-client-nav="true"`** — Intercepts clicks on descendant `<a>` links and `<form>` submissions, fetches the target URL with `Frosh-Partial: true`, and swaps matching `<Partial>` regions plus `<Head>` tags.
- **`f-partial="/path"`** — Fetches a dedicated partial endpoint URL while updating browser history to the link's `href` (or leaving history unchanged if no `href` is set).
- **`f-view-transition="true"`** — Wraps the DOM swap in `document.startViewTransition(...)` when supported by the browser.

```rust
nav { "f-client-nav": "true", "f-view-transition": "true",
    a { href: "/", "Home" }
    a { href: "/blog", "Blog" }
    a { href: "/feed?page=2", "f-partial": "/partials/feed?page=2", "Load more" }
}
```

### What Happens to `<head>`

The page's `<Head>` elements are merged into the document. `<title>` and the canonical link replace the one that is there. So does an element with the same `data-frosh-key`, `id`, `<meta name>`, `<meta property>` or `<meta http-equiv>`. An element that is already in the head, such as a shared stylesheet, is left alone and does not load again. Everything else is added, and stays on later pages.

A page without a `<title>` gets the one from your app wrapper, as it would on a full load. A response fetched through `f-partial` changes the title only if it has one.

## Detecting Partial Requests on the Server

Check `ctx.is_partial()` to tell whether the request was sent with `Frosh-Partial: true`:

```rust
pub async fn get(ctx: Context<AppState>) -> Response {
    if ctx.is_partial() {
        // Optionally skip heavy layout work and render only the partial(s)
    }
    ctx.render(rsx! {
        Partial { name: "feed", mode: PartialMode::Append,
            p { "Next item" }
        }
    })
}
```

Frosh automatically sets `Vary: Frosh-Partial` on rendered HTML responses so CDNs and browser caches never mix full-document and partial responses, and filters serialized `__FROSH_STATE__` islands to only those inside the returned partial boundaries.

## Keyed Island State Preservation

When a `<Partial>` swap updates a region containing islands with a matching `frosh_key` (Rust `#[island]`) or `island_key` (`<JsIsland>`), Frosh preserves the existing hydrated island instance and its client state instead of remounting it from scratch. Newly inserted islands are hydrated automatically via `window.__froshHydrateRoot` / `hydrateJsIslands`, and removed islands are unmounted, which runs a JS island's cleanup function.

An island matches when both its key and its component (for a JS island, its module and export) are the same. A preserved island keeps the props and slot content it was mounted with, whatever the new response holds. When new props should give a new island, make them part of the key:

```rust
UserCard { user: user.clone(), frosh_key: format!("user-{}", user.id) }
```

## Signals After Navigation

A partial response carries the values of the `IslandSignal`s its islands use. They replace the values in the browser, and islands that stay on the page follow. For example, if the visitor raised a `cart` signal to 5 and the next page sends 4, every island bound to `cart` shows 4.

A signal that the response does not carry, such as one an island makes for itself with `IslandSignal::named(...)`, keeps its value while an island is still bound to it. Otherwise it starts again from its initial value.

## Active Link Attributes

Frosh automatically marks rendered `<a href="...">` links against the current request URL:

- **`data-current="true"`** and **`aria-current="page"`** — Exact path match
- **`data-ancestor="true"`** — Ancestor path match (e.g. `/blog` when viewing `/blog/hello`)

This lets you style active navigation links in pure CSS without any client JavaScript:

```css
nav a[data-current="true"] {
  font-weight: 700;
}
nav a[data-ancestor="true"] {
  text-decoration: underline;
}
```
