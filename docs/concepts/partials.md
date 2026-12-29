# Partials & Client Navigation

Partials let you update specific regions of a page from server-rendered HTML without a full browser reload — keeping surrounding DOM and island state intact, just like Fresh 2.

## Defining a `<Partial>`

Wrap any server-rendered region in `<Partial name: "...", mode: ...>`:

```rust,rsx
section { id: "feed-box",
    Partial { name: "feed", mode: PartialMode::Replace,
        p { "Latest items..." }
    }
}
```

The name can be any text that is not empty, such as `format!("comment:{id}")`. A page and the response that updates it must use the same one.

### Partial Modes (`PartialMode`)

| Mode | Behavior |
| --- | --- |
| `PartialMode::Replace` *(default)* | Replaces the inner contents of the matching partial slot |
| `PartialMode::Append` | Appends new server-rendered nodes to the end of the slot |
| `PartialMode::Prepend` | Prepends new server-rendered nodes to the start of the slot |

### Regions in `_app.rs` and `_layout.rs`

A region can also live in a wrapper or a layout. This is the usual way to give a whole site client navigation, since every page then fills the same region:

```rust
// src/routes/_layout.rs
use frosh::prelude::*;

use crate::state::AppState;

pub fn layout(_ctx: &Context<AppState>, children: Element) -> Element {
    rsx! {
        nav { "f-client-nav": "true",
            a { href: "/", "Home" }
            a { href: "/blog", "Blog" }
        }
        Partial { name: "main", {children} }
    }
}
```

A partial response holds the outermost regions of the page and its layouts. An endpoint that serves one inner region, such as a "load more" list, would therefore answer with all of `main` when it renders inside this layout. Render it without the layouts:

```rust
// src/routes/partials/feed.rs
use frosh::prelude::*;

use crate::state::AppState;

pub fn config() -> RouteConfig {
    RouteConfig {
        skip_app_wrapper: true,
        skip_inherited_layouts: true,
        ..RouteConfig::default()
    }
}

pub async fn page(ctx: Context<AppState>) -> Element {
    let page = ctx.query_param("page").unwrap_or_default();
    rsx! {
        Partial { name: "feed", mode: PartialMode::Append,
            p { "The items of page {page}" }
        }
    }
}
```

## Enabling Client-Side Navigation

Opt into partial navigation on any ancestor element (or individual link/form) using Fresh's attributes:

- **`f-client-nav="true"`** — Intercepts clicks on descendant `<a>` links and `<form>` submissions, fetches the target URL with `Frosh-Partial: true`, and swaps matching `<Partial>` regions plus `<Head>` tags.
- **`f-partial="/path"`** — Fetches a dedicated partial endpoint URL while updating browser history to the link's `href`. On a link without `href`, or a button that submits no form, it swaps the regions in and leaves the address unchanged.
- **`f-view-transition="true"`** — Wraps the DOM swap in `document.startViewTransition(...)` when supported by the browser.

```rust,rsx
nav { "f-client-nav": "true", "f-view-transition": "true",
    a { href: "/", "Home" }
    a { href: "/blog", "Blog" }
    a { href: "/feed?page=2", "f-partial": "/partials/feed?page=2", "Load more" }
}
```

### History and Redirects

When a request is redirected, the address becomes the page the redirect led to. After a `POST` answered with `303`, reloading requests that page and not the form's handler. A `307` or `308`, such as the ones from `trailing_slashes`, sends the form on to the new URL, and the answer from there is shown.

A redirect to another site, such as a payment page, works too. JavaScript cannot follow one, so Frosh answers a partial request with the target in a `Frosh-Location` header, and the browser loads it as an ordinary page. Your handler returns the same `ctx.redirect(...)` either way. A `307` or `308` asks the browser to send the form itself to the other site, and it does, with its files and the value of the submit button. The other site gets `Origin: null` and no `Referer`.

Back and forward request the entry's URL and show what the server answers. A region in `Append` or `Prepend` mode is replaced then, so going back over "Load more" links shows the items of the page in the address and not everything gathered so far.

If the answer has no region that the page has, such as a login page once the session is over, the browser reloads the entry instead. A visitor who follows a link before that goes where the link leads, and there is no reload. When the link leads to a file, the page they followed it from stays on screen until the next navigation: browsers do not tell a page that a download has begun, and a reload could end it.

### Scrolling and Focus

A new page scrolls to the address's `#fragment`, or to the top, and going back returns to where you were. Focus starts over as it does on a page load, on the first `autofocus` element if there is one. A field outside the swapped regions keeps focus, so a search form can submit itself on every `input` event while the reader types.

### What Happens to `<head>`

After a navigation the head holds what it would after a full load of the new page:

- The page's `<Head>` elements are added, by the same [deduplication rules](head.md#deduplication-rules) as on the server. An element that is already in the head, such as a shared stylesheet, is left alone and does not load again.
- The `<Head>` elements of the earlier page are removed. Those that they replaced in your app wrapper, such as its `<title>`, return.
- Elements that your own scripts added stay. So do those of an island that stays on the page.

If the response appends or prepends to a `<Partial>`, the earlier page's stylesheets and other elements without a key stay too, because its content does. A response fetched through `f-partial` only adds and replaces elements.

### Scripts in `<Head>`

A script in the new page's `<Head>` runs after a navigation as it does on a full load, and in the same order. A script that is already in the head does not run again. Any other runs each time its page is shown, also when the visitor goes back to it. A file that is still loading when the visitor moves on does not run any more. Put a script that should run once, such as a library, in your app wrapper's `<head>`.

The document stays the same across navigations, which a script can notice:

- `DOMContentLoaded` and `load` have fired long ago. The content is in place when a script of the head runs, so it can start right away.
- What earlier scripts declared is still there. A classic script with a `const` at its top level fails the second time, so wrap it in a block.
- The browser evaluates a module file only once. To run code on every visit, call a function of that file from an inline module.
- `document.write` erases the page.

With a `Content-Security-Policy` that names a nonce, give your scripts and styles `ctx.csp_nonce()` as usual. Frosh exchanges it for the nonce of the page that is open, which the browser goes by. A script file that the new page's policy allows by the hash in its `integrity` runs under `'strict-dynamic'` too.

A `<script>` in the content of a region is another matter: a navigation inserts it, but it never runs. Use an island, or put the script into `<Head>`.

### When a Response Cannot Be Swapped

A response is swapped when it is `text/html` and holds a `<Partial>` the current page also has. The status code does not matter, so an error page rendered in the same layout appears in place, and a form handler can answer `422` with the form and its messages. It has to come from one of `ctx`'s render methods, which write the [format](#detecting-partial-requests-on-the-server) that the browser reads.

Anything else becomes an ordinary page load of the link's URL: a page without a matching `<Partial>`, a text file or download, a redirect to another site, a failed connection. The address changes only once the response has arrived and can be shown.

A `POST` is never sent twice. If its response has no matching region, Frosh shows it in place of the page, or saves it when it is a file. Scripts in such a page do not run, and islands do not hydrate unless they are inside a `<Partial>`. If the connection fails, the page and the form stay as they were and the error goes to the console. Set `f-client-nav="false"` on a form whose response is a new kind of page; the browser then submits it itself.

If an error stops a swap half-way, Frosh logs it and loads the page in full. The load clears the console, so turn on **Preserve log** in the developer tools if links on your site unexpectedly load whole pages. The direct answer to a `POST` cannot be loaded again: the page then stays as far as the swap got.

### Forms

A form inside `f-client-nav` sends what the browser would send without it, so the same handler serves both. A `POST` form is sent urlencoded, or as `multipart/form-data` when its `enctype` says so. The submit button's `name`, `formaction`, `formmethod` and `formenctype` count, and so does its own `f-partial`. The fields of a `GET` form go into the address, and are added to the `f-partial` URL if there is one:

```rust,rsx
form { action: "/search", "f-client-nav": "true", "f-partial": "/partials/results",
    input { name: "q" }
    button { "Search" }
}
```

Forms with a `target`, `method="dialog"`, `enctype="text/plain"` or an `accept-charset` other than UTF-8, and submissions your own script has prevented, are left to the browser. So are links with a `target` or `download` attribute.

## Detecting Partial Requests on the Server

`ctx.is_partial()` is true when the browser sent `Frosh-Partial: true`. You seldom need it: a handler renders the same page either way, and Frosh sends the part that is needed. Use it to skip work for what lies outside the outermost `<Partial>`, because that is not sent.

The answer to such a request is not a page. It holds the page's `<Head>` elements, its outermost `<Partial>` regions, and the slots and state of the islands in them. After each of these parts comes a comment with a random number, `<!--frosh-part-...-->`, by which the browser tells where the part ends whatever HTML is in it. `ctx.render`, `ctx.render_stream`, `ctx.render_html` and their variants write this format. A body that your handler puts together itself does not have it, so the browser does not swap anything in and loads the URL as a full page.

Frosh automatically sets `Vary: Frosh-Partial` on rendered HTML responses so CDNs and browser caches never mix full-document and partial responses, and filters serialized `__FROSH_STATE__` islands and slots to those the returned partial regions use.

## Keyed Island State Preservation

When a `<Partial>` swap updates a region containing islands with a matching `frosh_key` (Rust `#[island]`) or `island_key` (`<JsIsland>`), Frosh preserves the existing hydrated island instance and its client state instead of remounting it from scratch. Newly inserted islands are hydrated automatically via `window.__froshHydrateRoot` / `hydrateJsIslands`, and removed islands are unmounted, which runs a JS island's cleanup function.

An island matches when both its key and its component (for a JS island, its module and export) are the same.

### New Props for a Preserved Island

A preserved island gets the props of the new page. It renders again with them, as a component does when its parent renders, and keeps its signals, its DOM nodes and the focus:

```rust
// src/islands/cart_button.rs
use frosh::prelude::*;

#[island]
pub fn CartButton(currency: String, start: i32) -> Element {
    let mut items = use_signal(|| start);
    rsx! {
        button { onclick: move |_| items += 1, "{items} items in {currency}" }
    }
}
```

If the next page sends another `currency`, the button shows it. If it sends another `start`, nothing changes, because `use_signal` reads its starting value only once. When new props should give a new island, make them part of the key:

```rust,rsx
CartButton { currency: "SEK", start: 2, frosh_key: "cart-of-user-7" }
```

A slot also gets the content of the new page. If it is open, its content is replaced like a region, so islands in it need a key of their own to keep their state. If it is closed, it opens with the new content.

A JS island gets new props if its module can take them. Preact and React components do. A module with its own `mount` function has to [return an `update` function](js-islands.md#new-props-after-a-navigation), and otherwise keeps the props it was mounted with.

If the new props do not decode in the browser, the island keeps its old ones. If it panics while it renders with them, it stops working and the rest of the page carries on. Frosh logs an error naming the island in both cases.

## Signals After Navigation

A partial response carries the values of the `IslandSignal`s its islands use. They replace the values in the browser, and islands that stay on the page follow. For example, if the visitor raised a `cart` signal to 5 and the next page sends 4, every island bound to `cart` shows 4.

A signal that the response does not carry, such as one an island makes for itself with `IslandSignal::named(...)`, keeps its value while an island that uses it stays on the page. Otherwise a new island starts it again from its initial value.

## Active Link Attributes

Frosh automatically marks rendered `<a href="...">` links against the URL the browser asked for, and again after each client navigation:

- **`data-current="true"`** and **`aria-current="page"`** — Exact path match
- **`data-ancestor="true"`** and **`aria-current="true"`** — Ancestor path match (e.g. `/blog` when viewing `/blog/hello`)

What counts is the path a link leads to in the browser, without its query. In an app with a [base path](routing.md#base-path) or mounted on another, that is the full path: at `/app/blog`, `/app/blog` and `?page=2` are marked and `/blog` is not. Links with a scheme or a host are left alone.

Frosh does not take a `<base href>` into account here. On a page that has one, start links with `/`, or a relative link may be marked for another page than it leads to.

This lets you style active navigation links in pure CSS without any client JavaScript:

```css
nav a[data-current="true"] {
  font-weight: 700;
}
nav a[data-ancestor="true"] {
  text-decoration: underline;
}
```
