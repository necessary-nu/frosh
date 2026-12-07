# Static Files, Assets & SCSS

Frosh serves static assets with `ETag` / `304 Not Modified` caching, supports content-hashed cache busting (`AssetManifest`), compiles SCSS natively via `grass`, and can embed all build assets into a single executable.

## Serving `static/` Files

Place files in `static/` and register `static_files("static")` on `App<S>`:

```rust
let app = App::<AppState>::new()
    .with(static_files("static"));
```

A file at `static/images/logo.svg` is served at `/images/logo.svg` with:

- Automatic `Content-Type` detection (`html`, `css`, `js`, `wasm`, `svg`, `png`, `jpg`, `webp`, `avif`, `woff2`, etc.)
- Strong `ETag` headers and `If-None-Match` → `304 Not Modified`
- Immutable cache headers (`Cache-Control: public, max-age=31536000, immutable`) when requested with a matching `__frosh=<hash>` query parameter or content-hashed filename
- Path traversal and null-byte protection

## Content-Hashed Asset Fingerprinting (`AssetManifest`)

Register an `AssetManifest` on `App<S>` to append deterministic `?__frosh=<hash>` cache-busters:

```rust
let manifest = AssetManifest::from_dir("static").unwrap_or_default();

let app = App::<AppState>::new()
    .asset_manifest(manifest)
    .with(static_files("static"));
```

Inside any route, layout, or `_app.rs`:

```rust
let css_href = ctx.asset("/styles.css");
let img_srcset = ctx.asset_srcset("/hero-1x.webp 1x, /hero-2x.webp 2x");

rsx! {
    Head { link { rel: "stylesheet", href: "{css_href}" } }
    img { src: "/logo.svg", srcset: "{img_srcset}" }
}
```

### Automatic `<img>` Asset Locking

During SSR, Frosh automatically rewrites local `<img src="/...">` attributes to include `?__frosh=<hash>` when the file is present in `AssetManifest`. To opt a specific image out, add `data-frosh-disable-lock="true"`:

```rust
img { src: "/logo.svg", "data-frosh-disable-lock": "true" }
```

## Built-In SCSS Compilation (`grass`)

Frosh compiles SCSS natively in Rust with `grass` (no Node or Sass CLI required).

### Via `frosh build` / `frosh dev`

Place your entrypoint at `assets/styles.scss` (with partials imported via `@import` / `@use` from `assets/`). `frosh build` automatically compiles `assets/styles.scss` into a hashed `/styles.<hash>.css` asset in `dist/assets/` (minified in `--release` mode), and `frosh dev` recompiles it immediately on change.

### Via `build.rs`

You can also compile `assets/styles.scss` directly into `static/styles.css` in `build.rs` so `cargo run` and `cargo test` always have up-to-date CSS:

```rust
let assets_dir = manifest_dir.join("assets");
let scss_entry = assets_dir.join("styles.scss");
if scss_entry.is_file() {
    let compressed = env::var("PROFILE").as_deref() == Ok("release");
    let compiled = frosh_build::compile_scss_to_file(
        &scss_entry,
        &manifest_dir.join("static/styles.css"),
        std::slice::from_ref(&assets_dir),
        compressed,
    )
    .expect("compile SCSS");
    for directive in frosh_build::format_scss_rerun_directives(&compiled) {
        println!("{directive}");
    }
}
```

## Embedded Assets (`static_files_embedded`)

For single-binary deployments without an external `static/` or `dist/assets/` directory on disk, use `frosh build --release --embed` together with `static_files_embedded(...)`. See [CLI & Deployment](../advanced/cli-and-deployment.md#single-binary-deployment---embed).
