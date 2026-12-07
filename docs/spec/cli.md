# CLI & Build Pipeline

## Dual-Target Release Build

> [spec:frosh:req:cli.dual-target-build]
> `frosh build` MUST compile a single-crate user application for both the
> `wasm32-unknown-unknown` client islands target (invoking `wasm-bindgen`
> and, under `--release`, `wasm-opt`) and the native server binary,
> outputting content-hashed client artifacts and an asset manifest.

> [spec:frosh:req:cli.single-binary-output]
> `frosh build --release --embed` MUST package compiled client WASM/JS
> bundles and `static/` files inside the native server executable so the
> binary deploys standalone with no external runtime dependencies.

## Smart Dev Server

> [spec:frosh:req:cli.smart-dev-watcher]
> `frosh dev` MUST classify filesystem changes across `static/`,
> `islands/`, and server sources: static asset changes MUST trigger
> immediate live reload with zero Cargo rebuilds, island-only edits MUST
> rebuild only the `wasm32` client bundle when server code is unchanged,
> and server edits MUST rebuild and restart the native server cleanly
> before signaling browser reload.

## Project Scaffolding

> [spec:frosh:req:cli.init]
> `frosh init` MUST scaffold a ready-to-develop dual-target Frosh project
> (`Cargo.toml`, `build.rs`, `src/lib.rs`, `src/main.rs`, `src/app.rs`,
> `src/state.rs`, starter `src/routes/` with generated `src/routes/mod.rs`,
> a starter `src/islands/` `#[island]`, `assets/styles.scss`, `static/`,
> and `.gitignore`) so the user can immediately run `frosh dev`,
> `frosh build`, or `cargo test`, refusing to overwrite an existing
> project unless `--force` is specified.
