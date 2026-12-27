# Headless Testing Engine

## Crate, Feature Gate & Re-exports

> [spec:frosh:def:testing.engine]
> `frosh-test` is Frosh's native headless testing engine, modeled on GPUI's
> headless test harness. It is re-exported from `frosh` under `frosh::test`
> (together with the `#[frosh::test]` attribute macro) only when the
> opt-in `test-support` feature is enabled. `test-support` MUST be off by
> default, MUST imply `test-client`, and MUST NOT add test machinery to
> production builds.

## Deterministic Scheduler & Virtual Clock

> [spec:frosh:req:testing.scheduler]
> `TestScheduler` and `TestExecutor` MUST drive foreground (`!Send`) and
> background (`Send`) tasks deterministically using a seed-controlled
> `StdRng` and a virtual `TestClock`. `run_until_parked` MUST poll ready
> tasks until none can make progress. `advance_clock` MUST advance virtual
> time and fire timers whose deadlines have passed in deterministic order.
> When parking is forbidden (the default), teardown or `run_until_parked`
> with unfinished pending work MUST fail with a diagnostic naming the
> unfinished task, including captured backtraces when `PENDING_TRACES=1` or
> `PENDING_TRACES=true` is set; `allow_parking` / `forbid_parking` MUST
> toggle that check.

## In-Memory DOM, Selector Queries & Dioxus Mutations

> [spec:frosh:req:testing.dom]
> `TestDocument` MUST maintain an in-memory HTML DOM tree parsed with
> HTML5 rules (supporting elements, text, comments, attributes, void
> elements, and `<template>` content), implement `dioxus::WriteMutations`
> for live subtree patching, support CSS selector queries (`query`,
> `query_all`) via `selectors`, and dispatch DOM events (`click`, `input`,
> `change`, `submit`, `keydown`, `keyup`, `focus`, `blur`, `mounted`) with
> target-to-root bubbling, `prevent_default`, and `stop_propagation`.

## Native Island Hydration & Host Traits

> [spec:frosh:req:testing.islands]
> `TestIslandRegistry` and `TestPage` MUST locate `<frosh-island>`
> elements (and custom wrapper elements) in a `TestDocument`, deserialize
> props from `__FROSH_STATE__`, and mount native Dioxus `VirtualDom`
> instances directly into the in-memory DOM without WASM or a browser.
> Hydrated islands MUST receive isolated per-page `SignalHub` state so
> `IslandSignal` updates propagate reactively across islands on the same
> page without leaking to other pages or tests. `SlotView` MUST revive
> `<template data-frosh-slot>` snapshots, hydrate nested islands inside
> them, and unmount them when hidden. `<Head>` inside an island MUST
> mirror, deduplicate, update, and restore elements in `document.head`.
> `use_window_event` and `use_document_event` MUST receive dispatched
> window and document events until unmount. A panic in an island MUST be
> isolated, logged, and leave other islands working.

## Full-Stack Headless Browser

> [spec:frosh:req:testing.browser]
> `TestApp` and `TestPage` MUST drive a Frosh `App<S>` portlessly in
> memory with a cookie jar tied to the virtual clock, redirect following,
> link clicks, `GET` and `POST` form submissions (urlencoded and
> multipart), `<Partial>` region swaps (`replace`, `append`, `prepend`,
> head delta, keyed island prop preservation, signal replacement),
> `f-client-nav` interception (respecting `f-client-nav="false"` and
> `f-partial`), and navigation history (`back`, `forward`, current URL).
> Tests MUST be able to inspect DOM nodes, text, attributes, form values,
> `<head>`, cookies, and recorded requests.

## Streaming SSR & Suspense

> [spec:frosh:req:testing.streaming]
> `TestApp` and `TestPage` MUST support streaming SSR responses produced by
> `ctx.render_stream(...)` (both full-page loads and `Frosh-Partial`
> navigations). A streaming response MUST expose the initial shell document
> with shell islands hydrated and interactive before pending suspense
> boundaries resolve, and MUST resolve streamed chunks (`__frosh_s_*` /
> `__frosh_r_*` swaps, late `__FROSH_STATE__` scripts, and late
> `<template data-frosh-slot>` snapshots) into the live DOM and hydrate
> newly arrived islands, slots, and `f-client-nav` links when stepped or
> flushed.

## Realtime Streams, File Uploads & Page Events

> [spec:frosh:req:testing.realtime-and-files]
> `TestApp` and `TestPage` MUST support portless in-memory WebSocket
> connections (`TestWebSocket` with text/binary/ping/close frames,
> subprotocol negotiation, and cookie/origin forwarding), Server-Sent
> Events streams (`TestEventSource` parsing `event`, `data`, `id`, and
> `retry` fields), `<input type="file">` multipart and urlencoded uploads
> (`set_file` / `set_files`), and arbitrary `window_event` /
> `document_event` dispatch to `use_window_event` / `use_document_event`
> listeners.

## Attribute Macro & Seed Sweeps

> [spec:frosh:req:testing.macro]
> `#[frosh::test]` MUST expand to a standard Rust `#[test]` compatible
> with `cargo test` and `cargo nextest`, supporting both synchronous and
> asynchronous functions, `Result` return types, and typed parameter
> injection (`&TestAppContext`, `&mut TestAppContext`, `StdRng`,
> `TestExecutor`). It MUST support `seed = N`, `seeds(...)`,
> `iterations = N`, `retries = N`, and `on_failure = "path"`, honor
> `SEED` and `ITERATIONS` environment variables, and report the failing
> seed on panic when running multiple seeds.

## Native Registry Codegen & Documentation

> [spec:frosh:req:testing.codegen-and-scaffold]
> `frosh-build` and `frosh::include_islands!` MUST expose a native
> `build_test_island_registry()` function under `#[cfg(server)]` whenever
> `frosh`'s `test-support` feature is enabled, while preserving
> `[spec:frosh:req:cli.generated-cfgs]` and leaving `IS_BROWSER`
> unchanged. The documentation MUST describe headless testing with
> `#[frosh::test]` and `TestApp`.
