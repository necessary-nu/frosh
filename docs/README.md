# Frosh Documentation

Welcome to the documentation for **Frosh** — a Fresh 2–equivalent full-stack islands web framework for Rust built on Poem and Dioxus 0.8.

## Table of Contents

### Getting Started
- [Introduction & Project Setup](getting-started/index.md) — Prerequisites, `frosh init`, the project's files, and adding Frosh to an existing crate.
- [Running Locally & Testing](getting-started/running-locally.md) — `frosh dev`, live reload, manual builds, and tests with `App::test_client()`.
- [Upgrading](getting-started/upgrading.md) — What an existing app has to change.

### Core Concepts
- [Routing](concepts/routing.md) — File-system routes (`routes/`), `frosh gen`, dynamic/optional/catch-all segments, route groups, typed params, and programmatic routing.
- [App Wrapper & Layouts](concepts/app-wrapper-and-layouts.md) — `_app.rs` (`<Document>`), nested `_layout.rs` inheritance, and `RouteConfig` opt-outs.
- [Middleware & State](concepts/middleware.md) — Onion-model middleware, typed `Context<S>` state, `_middleware.rs`, and `.use_middleware()` / `.with()`.
- [Error Pages](concepts/error-pages.md) — `HttpError`, directory-scoped `_error.rs` boundaries, `ctx.render_error()`, `.not_found()`, and `.on_error()`.
- [Islands (Rust / WASM)](concepts/islands.md) — `#[island]`, hydration boundaries, `<Slot>` / `<SlotView>`, shared `IslandSignal<T>`, `<If>` / `<Each>`, and `#[cfg(browser)]` / `#[cfg(server)]`.
- [JS/TS Islands & Server Bridge](concepts/js-islands.md) — `<JsIsland>`, `js_islands/` bundling (Preact/React/Vanilla/Web Components), server-side `JsBridge`, and WASM ↔ JS signals.
- [Partials & Client Navigation](concepts/partials.md) — `<Partial name mode>`, `f-client-nav`, `f-partial`, `f-view-transition`, keyed island preservation, and active link markers.
- [`<Head>` Management](concepts/head.md) — Server and client `<Head>` tags, deduplication rules, and CSP nonces.
- [Forms, Data Fetching & Streaming](concepts/forms-and-data-fetching.md) — Handlers + `ctx.page()`, async pages, streaming `<Suspense>` (`ctx.render_stream`), forms, and safe redirects.
- [Static Files, Assets & SCSS](concepts/static-files-and-assets.md) — `static/`, `ETag`/`304`, content-hashed `AssetManifest`, `ctx.asset()` / `ctx.asset_srcset()`, and `grass` SCSS compilation.
- [Search Engines & Crawlers](concepts/search-engines.md) — the site's address with `.origin()` and `ctx.absolute_url()`, `robots.txt` with `.robots()`, and `sitemap.xml` with `.sitemap()`.
- [Markdown & Syntax Highlighting](concepts/markdown.md) — `markdawn` + `ntreesitter`, YAML frontmatter, heading slugs, and nested table-of-contents extraction.

### Advanced & Operations
- [Security Middleware](advanced/security.md) — CORS, CSP (`{nonce}`), CSRF (`<CsrfInput>`), IP CIDR filter, `trust_proxy`, and trailing-slash canonicalization.
- [WebSockets & OpenTelemetry](advanced/websockets-and-observability.md) — `ctx.upgrade()` WebSockets and W3C `traceparent` OpenTelemetry tracing.
- [Plausible Analytics](advanced/plausible.md) — Server-side Plausible tracking, first-party script/event proxy, and deduplication via `frosh-plausible`.
- [GraphQL](advanced/graphql.md) — Serving an API with `async-graphql`, querying one before render and from islands, and subscriptions.
- [CLI, Deployment & Fresh 2 Migration](advanced/cli-and-deployment.md) — `frosh gen`, `frosh dev`, `frosh build --release --embed`, WASM size tuning, and a Fresh 2 → Frosh cheat sheet.

### Formal Specification
- [`docs/spec/`](spec/) — Requirement-level specification documents tracked against the codebase and test suite.
