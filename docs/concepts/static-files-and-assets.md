# Static Files, Assets & SCSS

Frosh serves static assets with `ETag` / `304 Not Modified` caching, supports content-hashed cache busting (`AssetManifest`), compiles SCSS natively via `grass`, and can embed all build assets into a single executable.

## Serving `static/` Files

Place files in `static/` and register `static_files("static")` on `App<S>`. An app made by `frosh init` does so in `src/app.rs`:

```rust,fragment
let app = App::<AppState>::new().with(static_files("static"));
```

A file at `static/images/logo.svg` is served at `/images/logo.svg` with:

- A `Content-Type` from the file's extension, covering common web, image, audio, video, font and document types. A file with any other extension is sent as `application/octet-stream`, and since responses carry `X-Content-Type-Options: nosniff`, browsers do not guess a better type
- Strong `ETag` headers and `If-None-Match` → `304 Not Modified`
- Byte ranges (`Range` → `206 Partial Content`), so that browsers can seek in audio and video, and Safari can play them at all. Ranges always come from the uncompressed file
- Immutable cache headers (`Cache-Control: public, max-age=31536000, immutable`) when the URL carries the hash of the file's content, in a `__frosh=<hash>` query parameter or in the file name, as in the `app.<hash>.js` that `frosh build` writes. A hash that does not match the file does not count, and neither does one that some other tool put into the name: those responses are revalidated by `ETag`
- A directory's `index.html` at the directory's path (`static/talk/index.html` at `/talk`), as in Fresh
- A precompressed sibling (`logo.svg.br`, `logo.svg.gz`) in place of the file when the browser accepts that encoding. A sibling that no longer matches its file, because only the file was edited, is ignored

Anything `static_files` cannot serve goes on to your other middleware and routes. That includes paths that try to leave the directory (`/../secret`, `/%2e%2e/secret`, a symbolic link to a file outside it): no file is opened for them, and unless a route matches they end in a `404`. `frosh build` fails and names the file when `static/` holds a link that leads out of it, so put a copy there. A link to another file or directory inside `static/` is fine.

### One path per file

A file has exactly one path, so a middleware registered before `static_files` can guard files by comparing `ctx.url().path()`:

```rust,fragment
let app = App::<AppState>::new()
    .use_middleware(|ctx| async move {
        let path = ctx.url().path();
        if path == "/private" || path.starts_with("/private/") {
            return Err(HttpError::unauthorized("Sign in first").into());
        }
        ctx.next().await
    })
    .with(static_files("static"));
```

`/private%2Fkey.txt`, `//private/key.txt`, `/PRIVATE/key.txt` and `/private/key.txt/` find no file. Names are escaped only where a URL requires it: `a b.txt` is `/a%20b.txt` and `100%.txt` is `/100%25.txt`, but `logo@2x.png` is `/logo@2x.png` and not `/logo%402x.png`. Links made with JavaScript's `encodeURI` fit, while `encodeURIComponent` escapes too much. The `index.html` of a directory is the one file with two paths, its own and that of the directory.

## Compression

Like Deno, an `App` compresses compressible responses (HTML, CSS, JavaScript, JSON, WASM, SVG, ...) with brotli or gzip, whichever the browser prefers. `frosh build --release` also writes maximum-quality brotli and gzip siblings for every compressible asset of 1 KiB or more, embedded too under `--embed`, so the island bundle is served at its smallest without compressing it per request.

## Content-Hashed Asset Fingerprinting (`AssetManifest`)

Register an `AssetManifest` on `App<S>` to append deterministic `?__frosh=<hash>` cache-busters:

```rust,fragment
use std::path::Path;

let manifest = AssetManifest::from_dir(Path::new("static")).unwrap_or_default();

let app = App::<AppState>::new()
    .asset_manifest(manifest)
    .with(static_files("static"));
```

The files are hashed once, when the app starts. Under `frosh dev` they are hashed again after each edit, so an edited file gets a new URL without a restart.

Inside any route, layout, or `_app.rs`:

```rust,fragment
let css_href = ctx.asset("/styles.css");
let img_srcset = ctx.asset_srcset("/hero-1x.webp 1x, /hero-2x.webp 2x");

rsx! {
    Head { link { rel: "stylesheet", href: "{css_href}" } }
    img { src: "/logo.svg", srcset: "{img_srcset}" }
}
```

`asset_srcset` reads its argument as a browser reads `srcset`: URLs may contain commas, so separate candidates with a comma and a space.

### Automatic `<img>` Asset Locking

During SSR, Frosh automatically rewrites local `<img src="/...">` attributes to include `?__frosh=<hash>` when the file is present in `AssetManifest`. To opt a specific image out, add `data-frosh-disable-lock="true"`:

```rust,rsx
img { src: "/logo.svg", "data-frosh-disable-lock": "true" }
```

### Below a base path

With [`.base_path("/app")`](routing.md#base-path), keep naming files as they are in `static/`: `ctx.asset("/styles.css")` returns `/app/styles.css?__frosh=<hash>`. A path that is not in the manifest gets the base path too, one that starts with it already does not get it twice, and absolute URLs stay as they are.

A URL that you write into a page by hand is the one the browser loads, so it needs the base path: `<img src="/app/logo.svg">` gets its hash, `<img src="/logo.svg">` is left alone. The same goes for the module path of a `JsIsland`, which you can wrap in `ctx.asset(...)`.

On a page of a mounted app, `ctx.asset` adds the base path of the outermost app, but not the prefix the app is mounted at. If the mounted app serves its own files, write that prefix yourself: `ctx.asset("/admin/chart.css")`.

## Built-In SCSS Compilation (`grass`)

Frosh compiles SCSS natively in Rust with `grass` (no Node or Sass CLI required).

### Via `frosh build` / `frosh dev`

Place your entrypoint at `assets/styles.scss` (with partials imported via `@import` / `@use` from `assets/`). `frosh build` automatically compiles `assets/styles.scss` into a hashed `/styles.<hash>.css` asset in `dist/assets/` (minified in `--release` mode), and `frosh dev` recompiles it immediately on change.

### Via `build.rs`

The `frosh_build::build()` of every app compiles `assets/styles.scss` to `static/styles.css` too, minified in release builds, and runs again when a file it imports has changed. To compile other stylesheets, name each one, `styles.scss` included:

```rust
// build.rs
fn main() {
    frosh_build::Builder::new()
        .scss("assets/styles.scss", "static/styles.css")
        .scss("assets/admin.scss", "static/admin.css")
        .run()
        .expect("frosh build failed");
}
```

`.no_scss()` turns SCSS off.

## Embedded Assets (`static_files_embedded`)

For single-binary deployments without an external `static/` or `dist/assets/` directory on disk, use `frosh build --release --embed` together with `static_files_embedded(...)`. See [CLI & Deployment](../advanced/cli-and-deployment.md#single-binary-deployment---embed).
