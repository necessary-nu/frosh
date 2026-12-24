# Islands & Client Hydration

## Island Macro, Discovery & SSR Boundary

> [spec:frosh:def:islands.attribute]
> `#[island]` is a procedural macro marking a Dioxus component as an
> interactive client hydration boundary compiled for both native SSR and
> `wasm32` client targets. It accepts an optional `wrapper = "<tag>"`
> parameter for HTML contexts (such as tables or SVG) where custom
> elements are invalid.

> [spec:frosh:req:islands.wrapper-names]
> The wrapper of an island MUST be the lowercase name of an HTML, SVG or
> custom element that holds markup. That excludes void elements such as
> `<img>`, raw text elements such as `<script>` and `<title>`, and `<math>`,
> `<noscript>`, `<object>`, `<svg>` and `<template>`. An `#[island]` with any
> other `wrapper` MUST NOT compile. The wrapper of a `<JsIsland>` is known
> only when it renders, so one that cannot be used MUST be logged as an error
> and replaced by the default.

> [spec:frosh:req:islands.discovery+1]
> `frosh-build` MUST auto-discover island modules under `islands/**` and
> co-located `routes/**/_islands/**` (supporting both `snake_case` and
> `PascalCase` filenames and component names) and emit a compiled island
> registry manifest. It MUST find a function with the `#[island]` attribute
> however the code is laid out, also in what a macro is given, and MUST NOT
> take one from a comment, a string or an item under `#[cfg(test)]`. When a
> file with islands cannot be read as Rust, generation MUST fail, naming the
> file and the line.

> [spec:frosh:req:islands.colocated-folders]
> An `_islands` folder below the routes directory, whatever the folders above
> it are called, MUST work like `islands/` and `js_islands/`: its Rust and JS
> islands render on the server and hydrate in the browser. The generated routes
> module MUST declare one module for each folder that holds a Rust island,
> named after the folder that `_islands` is in (`blog_slug_islands` for
> `routes/blog/[slug]/_islands/`) and exporting every island in it. The page
> and the browser's registry MUST use that same module. The names of its JS
> islands MUST start with the module's name. Two Rust islands with the same
> name MUST fail the build, since pages refer to an island by its name.

> [spec:frosh:req:islands.ssr-boundary+1]
> When rendering an outermost `#[island]` on the server, Frosh MUST render
> an isolated Dioxus `VirtualDom` with `dioxus-ssr`,
> wrap the output in `<frosh-island data-frosh-island="<name>" data-frosh-id="<id>" style="display:contents">`
> (or the configured `wrapper` element), and serialize all `serde` props
> into the page's `__FROSH_STATE__` JSON payload.

> [spec:frosh:req:islands.unserializable-props]
> When the props of an outermost `#[island]`, or the value of a signal among
> them, fail to serialize, the server MUST log an error naming the island and
> render its HTML without a hydration boundary. The rest of the page MUST
> render and hydrate as usual, including any island nested inside it.

> [spec:frosh:req:islands.outermost-nesting]
> When an `#[island]` directly renders another `#[island]` inside its own
> component body, the server MUST render the inner island as an ordinary
> child inside the outer island's `VirtualDom` without emitting a nested
> `<frosh-island>` hydration boundary.

> [spec:frosh:def:islands.is-browser]
> `IS_BROWSER` is a compile-time `bool` constant equal to `true` on
> `wasm32` client targets and `false` on native server targets.

## Client Hydration & Runtime Head

> [spec:frosh:req:islands.hydration-isolation]
> A Rust or JS island that fails to hydrate, whether its props do not
> decode, its module does not load, or its code panics or throws, MUST NOT
> keep other islands on the page from hydrating or working. The client MUST
> log an error that names the island and MUST leave the island's server
> HTML in place. A JS island MUST NOT wait for another island's module. An
> element whose component or module differs from the state entry with its
> id belongs to another response, and MUST be skipped.

> [spec:frosh:req:islands.later-panics+3]
> A Rust island that panics after it hydrated MUST NOT keep others from
> working, and the client MUST log an error that names it. One that panics in
> an event handler of its elements, or in a handler or a callback that this
> one calls, MUST go on, unless a signal that only this island has stays
> borrowed. It then MUST start again, as after a panic in a render, a task or
> an effect (see `islands.restart`).
>
> An `IslandSignal` that the code was reading or writing when it panicked
> MUST return to the last value that the islands shared, and MUST go on
> working in every island that has it.

> [spec:frosh:req:islands.restart]
> An island that starts again MUST render in the same place, with its current
> props and the current values of its `IslandSignal`s, and with everything
> else as at first. Nothing of the former one may go on: no task, listener or
> element in the document's head. A slot that the former one had open MUST
> keep its content, with the state of the islands in it, if the new one opens
> it in its first render. The client MUST log that the island started again.
>
> If the new one panics in its first render, or if the island breaks for the
> fourth time within a minute, it ends: the client MUST leave on the page what
> it last showed, and it MUST NOT handle any more events. The islands in its
> slots MUST go on.

> [spec:frosh:req:islands.page-events]
> `use_window_event` and `use_document_event` MUST call their handler, the one
> of the last render, for each such event from when the island is hydrated
> until the component goes or the island ends. They MUST do nothing on the
> server. When the handler panics, the client MUST log an error that names the
> island, and the island MUST go on and hear the events after that one.

> [spec:frosh:req:islands.real-hydration]
> On `wasm32` client targets, `frosh-client` MUST locate every
> `<frosh-island>` mount element in the DOM, deserialize its props from
> `__FROSH_STATE__`, and hydrate it in place via
> `dioxus_web::Config::new().rootelement(el).hydrate(true)` without
> discarding and recreating the server-rendered DOM nodes.

> [spec:frosh:req:islands.client-head+2]
> An island that renders `<Head>` MUST hydrate like any other. Its elements,
> and every later change to them, MUST be applied to `document.head` as DOM
> nodes, never as HTML text, using the same deduplication rules as
> server-side `<Head>` rendering. An element that is already in the head
> MUST NOT be added again, and one that the server sent for the island MUST
> give way to what the island renders instead. When the `<Head>` goes away,
> its elements MUST be removed, and those they replaced MUST return. An
> element that the page or another island has too MUST stay.

> [spec:frosh:req:islands.client-json]
> The client MUST leave it to the browser to parse and print JSON. It MUST
> NOT contain `serde_json` or code that prints floats, unless an app's own
> code uses them. Props and signal values of any `serde` type, other than the
> `RawValue` of `serde_json`, MUST arrive in a Rust island as `serde_json`
> would read them, with every digit of an integer, and in a JS island as
> `JSON.parse` would read them. Two values of a signal MUST count as equal
> when `serde_json` would make the same JSON of them. When props do not
> decode, the error MUST name the field and the type that was expected.

## Server-Rendered Slots

> [spec:frosh:def:islands.slot-type]
> `Slot` is an island prop type carrying server-rendered RSX children
> whose Rust component code is excluded from the `wasm32` client bundle.

> [spec:frosh:req:islands.slot-reviver+2]
> On the server, `Slot` props MUST render their child `Element` tree
> inline within the island HTML and emit a `<template data-frosh-slot="<id>">`
> snapshot while recursively discovering nested islands and slots inside
> the slot, each with an id unique to the page. On the client, hydrating
> the island MUST leave the server-rendered slot DOM nodes in place and
> hydrate any nested `<frosh-island>` elements contained within them. An
> island that shows a slot later, or shows it again, MUST get the content
> that came in the same response as its props, with the islands in it
> hydrated. Hiding a slot MUST unmount the islands in it.

> [spec:frosh:req:islands.slot-events+1]
> An event inside a slot MUST run the handlers of the islands around the
> slot as if it bubbled there through the DOM, unless a handler of an island
> in the slot stops it. Stopping it MUST NOT keep it from the other listeners
> on the page. An event MUST NOT run a handler of an element outside its
> path, or of an island that has failed.

## Cross-Island Signals & Control Flow

> [spec:frosh:def:islands.shared-signal]
> `IslandSignal<T>` is a serializable reactive signal handle carrying a
> page-scoped signal identifier and a `serde`-serializable initial value.

> [spec:frosh:req:islands.signal-sync+1]
> When an `IslandSignal<T>` is passed to one or more Rust or JS islands on
> a page, the server MUST serialize its initial value once under
> `__FROSH_STATE__.signals`, whether or not the signal is serialized while
> an island renders. Client hydration MUST bind every referencing island to
> the same live value, so that mutations propagate reactively across
> islands.

> [spec:frosh:req:islands.signal-isolation]
> The server MUST render an `IslandSignal<T>` with the initial value that
> handle was created with. It MUST NOT store signal values outside the
> response they belong to, so that no request can read or change a value of
> another.

> [spec:frosh:req:islands.signal-references+1]
> Only `IslandSignal` makes a signal, and only `Slot` a slot. All other JSON in
> island props and in signal values MUST reach Rust and JS islands unchanged
> and MUST NOT name or change either, whatever its keys are, because it can
> come from another visitor. The page MUST NOT contain anything that makes
> data pass for one in another response.

> [spec:frosh:req:islands.unnamed-signals]
> Each signal made with `IslandSignal::new` MUST get an identifier that no
> other signal shares: not one inside a `Slot`, in another boundary of a
> streamed page, or in another response.

> [spec:frosh:req:islands.signal-lifetime+2]
> A signal that an island or the content of its slots has MUST keep its value
> for as long as the island is on the page, even while no component is bound
> to the signal or the slot is closed. A signal that a component made with
> `IslandSignal::new` in the browser MUST stay while a handle to it is left,
> and MUST go with the last one, unless it was serialized or its id was read. When a client navigation has removed
> the last such island of an unnamed signal, the Rust and the JS signal hub
> MUST drop it. The JS hub MAY drop one that no JS island on the page has, and
> MUST then take the live value from the Rust hub when a slot opens. A signal
> inside the value of another counts as belonging to whatever has the other.
> Named signals MUST stay.

> [spec:frosh:def:islands.control-flow-helpers]
> `<If>` and `<Each>` are built-in reactive helper islands that subscribe
> to `IslandSignal` state to conditionally render or iterate client UI.

## Client Bootstrap & Partial Hydration Bridge

> [spec:frosh:req:islands.load-on-use]
> A release of an app with several Rust islands MUST NOT send a page the code
> that only islands of other pages use. It MAY do so with an island whose own
> code is small. Every part MUST be loaded once at most, from an address that
> changes with its content. The page MUST name the code of the islands that it
> shows, for the browser to fetch early. An island whose code arrives after it
> has left the page MUST NOT be hydrated.
>
> When the code of an island does not load, its server HTML MUST stay in place
> and the error MUST name the island. Other islands MUST work, and a later
> page with that island MUST ask for the code again.
>
> The build MUST keep all islands in one module when the app sets
> `split-islands = false`, and when `wasm-opt` is not installed, which MUST be
> said.

> [spec:frosh:req:islands.client-boot]
> `frosh-build` MUST generate a `wasm32` island registry bootstrap and
> `wasm-bindgen` entrypoints that hydrate the initial document and expose
> `window.__froshHydrateRoot` to `js/runtime.js` for partial swaps; SSR
> MUST automatically inject the `<script type="module">` client boot
> loader (carrying the CSP nonce when present) on pages with islands or
> `f-client-nav`, while omitting scripts on purely static pages.

## JavaScript / TypeScript Compatibility Bridge

> [spec:frosh:req:islands.js-island]
> `<JsIsland>` MUST render a mount boundary (`<frosh-js-island>` or
> configured wrapper) carrying optional SSR fallback or pre-rendered HTML
> and serialize `{ id, module, export, props }` into
> `__FROSH_STATE__.js_islands`. SSR MUST inject the client boot loader
> on pages containing `<JsIsland>` (omitting WASM init when no Rust
> islands exist), and `js/runtime.js` MUST lazily `import()` only the JS
> island modules present in the rendered root (initial load and partial
> swaps), invoke their mount/cleanup lifecycle, and expose a
> bi-directional signal bridge synchronized with `IslandSignal`.

> [spec:frosh:req:islands.js-in-rust]
> `<JsIsland>` rendered by a Rust island's own component MUST be rejected
> with a message that names the module and points to `Slot`. A `<JsIsland>`
> inside a `Slot` MUST mount whenever the slot is shown.

> [spec:frosh:req:islands.js-bundle+1]
> `frosh-build` MUST discover JS/TS/JSX/TSX island modules under
> `js_islands/**` and `islands/**` (emitting a manifest and
> `cargo:rerun-if-changed` directives), and `frosh build` MUST bundle
> discovered JS islands (supporting `deno bundle`, `bun build`,
> `esbuild`, or direct ESM copy, with automatic Preact/React/mount adapter
> shimming) into fingerprinted `/_frosh/js/<name>.<hash>.js` assets
> loaded by `ClientBootConfig`. What framework a component is for MUST be
> taken from the first of these that tells: a `// @frosh-adapter` line, a
> `@jsxImportSource` comment, its imports, and the JSX setting of the
> nearest `deno.json` or `tsconfig.json` that has one. Without any, it is
> Preact.

> [spec:frosh:req:islands.js-asset-urls]
> `ClientBootConfig` MUST know every bundled JS island by its name, whatever
> its file is called, and give the browser a percent-encoded URL for it. It
> MUST NOT list the files that islands share or load later as islands.

> [spec:frosh:req:islands.js-fallback]
> When a Preact or React component mounts in a `<JsIsland>` without
> server-rendered HTML, it MUST replace the fallback children that the
> server sent. With server-rendered HTML it MUST hydrate that HTML.

> [spec:frosh:req:islands.js-server-bridge]
> `frosh-server` MUST provide a persistent, multiplexed NDJSON
> `JsBridge` worker (`deno`, `bun`, or `node`) allowing async Rust
> handlers to invoke exported JS/TS functions (`call`), read module
> constants, and optionally pre-render JS/Preact island HTML on the
> server with per-call timeouts and automatic worker restart on exit.

> [spec:frosh:req:islands.js-bridge-packages+1]
> `JsBridge` MUST resolve npm packages, including the renderer packages it
> loads itself, from the `node_modules` of the project directory and its
> parents on `deno`, `bun`, and `node`, so that a component and its
> renderer share one copy of a package. On `deno`, `npm:`, `jsr:` and
> `node:` specifiers MUST resolve whether or not the project's
> `package.json` lists them; a project's `deno.json` MUST keep applying,
> with its import map and its own rules for npm packages; and resolution
> MUST NOT widen the sandbox. Modules MUST be able to start worker threads
> and child processes as they could outside `JsBridge`, within the limits
> of the sandbox.

> [spec:frosh:req:islands.js-bridge-isolation]
> Only the worker's own reply MUST complete a `JsBridge` call: whatever
> modules write to stdout or stderr MUST NOT answer, corrupt or delay one,
> and lines of output and replies MUST be bounded in size. Every call MUST
> end by its timeout, and with an error at once if its worker exits; a
> dropped call MUST leave nothing behind. A worker that stops answering
> MUST be replaced after a call times out, while one that still answers
> MUST be kept, with its other calls. Neither spacing nor escapes in a
> module specifier MAY get it past the checks on schemes and on leaving
> the project, a permission entry MUST NOT grant more than one permission,
> and a module's stack trace MUST go to the log, not to the caller.
