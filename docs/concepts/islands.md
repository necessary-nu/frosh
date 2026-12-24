# Islands (Rust / WASM)

Frosh uses the **islands architecture**: pages render on the server as static HTML and ship **zero WASM/JS** unless a page actually includes an interactive island.

## Creating an Island (`#[island]`)

Place Rust islands under `src/islands/` (or `islands/`) and annotate the component with `#[island]`:

```rust
// src/islands/counter.rs
use frosh::prelude::*;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "counter",
            button { onclick: move |_| count += 1, "Count: {count}" }
        }
    }
}
```

Declare each new file in `src/islands/mod.rs`: `pub mod counter;`, and `pub use counter::Counter;` for a shorter path. Then use the island in any page, layout or server component like a normal Dioxus component:

```rust
// src/routes/count.rs
use frosh::prelude::*;

use crate::islands::Counter;
use crate::state::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! {
        h1 { "Interactive Counter" }
        Counter { initial: 3 }
    }
}
```

The build finds islands by reading these files, so the name of each must be written out. A macro may contain `#[island] pub fn Counter`, but an island that a macro names (`fn $name`) is not found and stays static HTML. Islands under `#[cfg(test)]` are left out.

### Event Handlers and Closures

Write event handlers in islands, and other closures inside a component. In the `rsx!` of a page function, a layout or a handler, `onclick: move |_| { ... }` and closures passed as props panic, and the request ends with a `500` error, because Dioxus creates them only while a component runs.

What a visitor can click needs code in the browser, so make it an island, like `Counter` above. If the closure is for the server only, for example to tell a table how to show each row, move the markup into a component of its own:

```rust
// src/routes/team.rs
use frosh::prelude::*;

use crate::state::AppState;

#[component]
fn List(items: Vec<String>, show: Callback<String, Element>) -> Element {
    rsx! {
        ul {
            for item in items {
                li { {show.call(item)} }
            }
        }
    }
}

#[component]
fn Members(names: Vec<String>) -> Element {
    rsx! { List { items: names, show: |name| rsx! { strong { "{name}" } } } }
}

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! { Members { names: vec!["Ada".to_owned(), "Grace".to_owned()] } }
}
```

An `onclick` in a component that is not an island renders, but nothing happens on a click: the server sends HTML only.

### Events of the Window and the Document

Some events happen outside every element of an island, such as `resize`, or a key that is pressed anywhere on the page. `use_window_event` and `use_document_event` listen to them:

```rust
// src/islands/menu.rs
use frosh::prelude::*;

#[island]
pub fn Menu() -> Element {
    let mut is_open = use_signal(|| false);
    use_window_event("keydown", move |event| {
        if event.data::<KeyboardData>().key() == Key::Named(NamedKey::Escape) {
            is_open.set(false);
        }
    });
    rsx! {
        button { onclick: move |_| is_open.toggle(), "Menu" }
        if is_open() {
            nav { a { href: "/about", "About" } }
        }
    }
}
```

They start once the island is hydrated, and stop when the component goes, also after a client navigation. On the server they do nothing. `event.data::<T>()` answers what a handler of an element would get, so `T` has to fit the event. `event.prevent_default()` works as usual.

Prefer them to `add_event_listener` from `web-sys`. You would have to remove such a listener yourself, and Frosh cannot tell which island it belongs to when it panics.

### Islands Beside Their Routes (`_islands/`)

An island that only one part of the site uses can live beside its routes, in a folder called `_islands`. `frosh gen`, `frosh dev` and `frosh build` declare the folder in `routes/mod.rs`, as a module named after the folder around it, and export every island from there:

| Folder | Import |
| --- | --- |
| `routes/_islands/` | `use crate::routes::islands::Banner;` |
| `routes/blog/_islands/` | `use crate::routes::blog_islands::LikeButton;` |
| `routes/blog/[slug]/_islands/` | `use crate::routes::blog_slug_islands::Comments;` |
| `routes/(marketing)/_islands/` | `use crate::routes::marketing_islands::Newsletter;` |

The folder needs no `mod.rs`. Each file in it is a module, so one can use another through `super`, for example `use super::format::format_date;`. If you do write `_islands/mod.rs`, it declares the modules instead, as `src/islands/mod.rs` does.

A JS island in `routes/(marketing)/_islands/Chart.ts` is called `"marketing_islands/Chart"` in [`JsIsland { module: ... }`](js-islands.md#rendering-jsisland-from-rust).

Pages refer to a Rust island by the name of its component, so the build fails if two islands have the same name, even in different folders.

### How SSR & Hydration Work

1. **Server render:** `#[island]` wraps the rendered HTML in `<frosh-island data-frosh-island="Counter" data-frosh-id="0" style="display:contents">...</frosh-island>` and records its serialized JSON props in `<script id="__FROSH_STATE__" type="application/json">`.
2. **Conditional boot script:** If a page has zero Rust islands, Frosh injects **no WASM boot script at all**. When Rust islands are present, Frosh injects a tiny `<script type="module">` that loads the hashed WASM bundle and calls `frosh_hydrate_document()`. In a release, larger islands are files of their own, and a page [loads only those that it has](../advanced/cli-and-deployment.md#islands-that-load-on-use).
3. **In-place hydration:** `frosh-client` deserializes props from `__FROSH_STATE__`, syncs any SSR `<textarea value>` / `<select value>` DOM properties, and hydrates each `<frosh-island>` in place with `dioxus-web`, marking `data-frosh-hydrated="1"`.

Props must serialize to JSON. If an island's props fail to, for example because they contain a map whose keys are tuples, the page still shows the island's HTML, but the island is not interactive and the server logs an error that names it.

A prop or a signal can have any type that `serde` writes and reads, except `RawValue` of `serde_json`. The browser parses the JSON, so `serde_json` is not in the download unless your own islands use it. A prop of type `serde_json::Value` adds about 5 KB of compressed WASM, and an island that parses text with `serde_json` about 15 KB.

If an island fails in the browser, because its props do not decode or its first render panics, Frosh logs an error that names the island and leaves its server HTML in place, without event handlers. The other islands keep working. A common cause is a component that renders different elements on the server and in the browser: hydration needs the first render to be the same on both. An infinite `f64` does not decode either, because JSON turns it into `null`.

An island that fails on the server fails the page, like [any other component](error-pages.md#panics-and-failing-components), unless it is in an `ErrorBoundary`. A panic in the browser ends the island even if a boundary in it is meant to take the error: the server's HTML stays as it was, with the fallback, and the islands in its slots work.

### When an Island Panics Later

If only an event handler panics, the island goes on, without what the handler would still have done. Frosh logs an error that names the island. That includes the handlers of [`use_window_event` and `use_document_event`](#events-of-the-window-and-the-document), but not a listener that you add with `web-sys`: its error only has the message and its place in the code.

An island that panics in a render, a task or an effect starts again. So does one whose handler panicked while it was reading or writing a signal from `use_signal`: the signal stays locked, because its value may be half changed. The new island takes the place of the broken one:

| | After the restart |
| --- | --- |
| Props, `IslandSignal`s | As they are now |
| `use_signal` and other hooks, text in the island's fields | As at first |
| Open slots, with the islands in them | Unchanged |
| Effects and tasks | Run again |

An effect that sends a request when the island starts sends it again, so make sure that this does no harm.

If the new island panics in its first render, or if it breaks for the fourth time within a minute, Frosh gives up: the island keeps showing what it did and handles no more events.

An `IslandSignal` that a handler was writing when it panicked goes back to the last value that the islands shared. To keep the state in `use_signal` too, do what can fail before you write, such as checking the index before `items.write().remove(index)`, or change a copy and set that.

## Island Options

### Custom Wrapper Element (`wrapper = "..."`)

When an island renders inside strict HTML content models (such as `<table>` where `<frosh-island>` would be foster-parented out by the HTML parser), set a valid wrapper tag:

```rust
// src/islands/table_rows.rs
use frosh::prelude::*;

#[island(wrapper = "tbody")]
pub fn TableRows(label: String) -> Element {
    rsx! {
        tr { td { "{label}" } }
    }
}
```

The wrapper must be the lowercase name of an element that holds markup, or of a custom element. Any other name, such as `Section`, `img` or `script`, is a compile error.

### Keyed Preservation (`frosh_key`)

Every `#[island]` automatically accepts an optional `frosh_key: String` prop. When used inside a `<Partial>`, islands with matching keys keep their client state across partial swaps, and [take the props of the new page](partials.md#new-props-for-a-preserved-island):

```rust,rsx
Counter { initial: 3, frosh_key: "hero-counter".to_owned() }
```

## Passing Server-Rendered Children (`<Slot>` & `<SlotView>`)

You can pass arbitrary server-rendered RSX (including other islands!) into a Rust island without shipping the server component's code to WASM, using `Slot` and `SlotView`:

```rust
// src/islands/card.rs
use frosh::prelude::*;

#[island]
pub fn Card(heading: String, body: Slot) -> Element {
    rsx! {
        article { class: "card",
            h3 { "{heading}" }
            SlotView { slot: body }
        }
    }
}
```

In a page:

```rust,rsx
Card {
    heading: "Server Body".to_owned(),
    body: Slot::from_element(rsx! {
        p { "Rendered on the server only" }
        Counter { initial: 11 }
    }),
}
```

An open slot is part of the island's server HTML. Hydration leaves those nodes in place and hydrates the islands among them. Frosh also sends each slot as a `<template data-frosh-slot="...">`, so an island can show a slot later, hide it and show it again, or switch one `SlotView` between slots:

```rust
// src/islands/disclosure.rs
use frosh::prelude::*;

#[island]
pub fn Disclosure(body: Slot) -> Element {
    let mut open = use_signal(|| false);
    rsx! {
        button { onclick: move |_| open.toggle(), "Details" }
        if open() {
            SlotView { slot: body }
        }
    }
}
```

A slot starts from the server's HTML each time it is shown. Islands inside it unmount when it goes away and mount afresh when it comes back, so their local state is lost. Values in an `IslandSignal` are kept. To keep local state as well, hide the slot with CSS instead.

Events bubble out of a slot as they do in the DOM: a click on slotted markup, or in an island inside the slot, also runs an `onclick` around the `SlotView`. To keep the event from the islands around it, call `stop_propagation()` in the handler that comes first. Other listeners on the page, such as those of your own scripts, get the event all the same.

## Cross-Island Shared State (`IslandSignal<T>`)

Share reactive state between sibling islands (and JS islands!) with `IslandSignal::named(...)`. The page makes the signal and passes it to each island:

```rust
// src/routes/shop.rs
use frosh::prelude::*;

use crate::islands::{AddToCart, CartCount};
use crate::state::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {
    let count = IslandSignal::named("cart-count", 0);
    rsx! {
        CartCount { count: count.clone() }
        AddToCart { count }
    }
}
```

An island turns it into an ordinary Dioxus signal with `bind_signal()`. Writing to that signal updates every island that has the same one:

```rust
// src/islands/cart.rs
use frosh::prelude::*;

#[island]
pub fn CartCount(count: IslandSignal<i32>) -> Element {
    let count = count.bind_signal();
    rsx! {
        p {
            "{count} in the cart"
            if count() >= 5 {
                strong { " (free shipping)" }
            }
        }
    }
}

#[island]
pub fn AddToCart(count: IslandSignal<i32>) -> Element {
    let mut count = count.bind_signal();
    rsx! {
        button { onclick: move |_| count += 1, "Add" }
    }
}
```

Signals with the same name are one signal. `IslandSignal::new(...)` makes a signal without a name, which only the islands you pass it to share. Give a signal a name if islands must still share it after client navigation, because every response gives an unnamed signal a new identity.

The server renders each signal with the initial value you gave it. Signals become live in the browser: on the server `set` does nothing, and no value is kept between requests.

Two helper components render from a signal directly: `If` shows its children while an `IslandSignal<bool>` is true, and `Each` renders every item of an `IslandSignal<Vec<T>>`:

```rust
// src/islands/shelf.rs
use frosh::prelude::*;

#[island]
pub fn Shelf(is_open: IslandSignal<bool>, titles: IslandSignal<Vec<String>>) -> Element {
    rsx! {
        If { when: is_open,
            ul {
                Each { items: titles, render: |title: String| rsx! { li { "{title}" } } }
            }
        }
    }
}
```

## Nested Islands

Islands can freely render other islands inside their RSX tree:

```rust
// src/islands/outer_card.rs
use frosh::prelude::*;

use super::Counter;

#[island]
pub fn OuterCard(title: String, start: i32) -> Element {
    rsx! {
        section {
            h3 { "{title}" }
            Counter { initial: start }
        }
    }
}
```

## Environment Guards (`#[cfg(browser)]` / `#[cfg(server)]`)

An island is compiled for the server too. `frosh_build::build()` sets the `browser` cfg in the WASM build and the `server` cfg in the native one, so code that needs a browser goes behind `#[cfg(browser)]`:

```rust
// src/islands/window_width.rs
use frosh::prelude::*;

#[cfg(browser)]
fn window_width() -> Option<f64> {
    frosh::web_sys::window()?.inner_width().ok()?.as_f64()
}

#[cfg(server)]
fn window_width() -> Option<f64> {
    None
}

#[island]
pub fn WindowWidth() -> Element {
    let mut width = use_signal(|| None);
    use_effect(move || width.set(window_width()));
    rsx! {
        match width() {
            Some(width) => rsx! { "Your window is {width} pixels wide." },
            None => rsx! { "Measuring..." },
        }
    }
}
```

`use_effect` runs in the browser only, after hydration. That keeps the first render the same as the server's.

`frosh::web_sys` is the [`web-sys`](https://docs.rs/web-sys) crate with the features that Frosh needs itself. For others, such as `Audio`, add `web-sys` to your own `Cargo.toml` with the features you want. `cfg!(browser)` and `IS_BROWSER` from the prelude give the same answer as a `bool`.

## Build-Time Island Discovery

`frosh_build::build()` scans `src/islands/` (or `islands/`) and the `_islands/` folders of your routes in `build.rs`, generates the WASM hydration registry (`frosh_hydrate_document` and `frosh_hydrate_root`), and `frosh::include_islands!()` wires it into `src/lib.rs`. See [Getting Started](../getting-started/index.md#buildrs).

The registry refers to an island by its file's path, as `crate::islands::counter::Counter` for `src/islands/counter.rs`, so the build fails for an island in a file that is not named like a Rust module, such as `my-counter.rs`.
