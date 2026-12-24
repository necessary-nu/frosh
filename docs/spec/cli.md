# CLI & Build Pipeline

## Dual-Target Release Build

> [spec:frosh:req:cli.dual-target-build+2]
> `frosh build` MUST compile a single-crate user application for both the
> `wasm32-unknown-unknown` client islands target (invoking `wasm-bindgen`
> and, under `--release`, `wasm-opt`) and the native server binary,
> outputting content-hashed client artifacts and an asset manifest. When
> `wasm-opt` is not installed, it MUST finish without it and say so, and so
> it does without what `cli.std-for-size` and `cli.minified-client-js` need.
> A build that cannot start any other program MUST fail and name it.

> [spec:frosh:req:cli.wasm-release-profile+1]
> `frosh build --release` MUST compile the client with the
> `wasm-release` profile of the workspace root's `Cargo.toml`, or with
> defaults of its own when that manifest has none. A profile in any other
> manifest MUST NOT count, since Cargo ignores it. The defaults, and the
> profile that `frosh init` writes, MUST leave in the module what
> `wasm-bindgen` reads from it. A profile with `panic = "unwind"` MUST
> build too, whichever toolchain compiles the client.

> [spec:frosh:req:cli.std-for-size]
> `frosh build --release` MUST compile the standard library along with the
> client, for size. Only a nightly toolchain can do that. It MUST be one
> exact nightly that frosh pins, or the one that `client-nightly` under
> `[package.metadata.frosh]` names. The server and every other build MUST
> stay on the toolchain of the project, and so MUST the client when
> `client-nightly` is `false`. That toolchain MUST also be the one that
> chooses the versions which `Cargo.lock` lacks.
>
> A build MUST NOT install a toolchain or a component. When the nightly or
> its `rust-src` is missing, it MUST compile the client with the toolchain of
> the project, and say which command installs what is missing. When the
> nightly cannot compile the client, the error MUST name it and say how to
> choose another.

> [spec:frosh:req:cli.minified-client-js]
> `frosh build --release` MUST serve the runtime and what `wasm-bindgen`
> wrote to start the module minified, the latter as one file. It MUST do so
> with the bundler that it would take for JavaScript islands. What a script
> imports from outside of what `wasm-bindgen` wrote MUST stay an import, and
> a snippet that uses `import.meta` MUST stay a file of its own. When there
> is no bundler, or it fails at this, the build MUST finish with the scripts
> as they were written and say so. Every other build MUST serve them as they
> were written.

> [spec:frosh:req:cli.lib-name]
> `frosh build` and `frosh dev` MUST build an app whose library has another
> name than its package.

> [spec:frosh:req:cli.library-type]
> `frosh build` and `frosh dev` MUST refuse an app of which Cargo would make
> no WASM file, because it has no library or one without the crate type
> `cdylib`. They MUST do so before they compile anything, and say which file
> and which line are missing.

> [spec:frosh:req:cli.server-binary+1]
> `frosh build` and `frosh dev` MUST take from Cargo which binaries an app
> has. The server is the one that `default-run` names, or else the only one,
> whatever it is called, or else the one with the name of the package. When
> none of this tells, both MUST fail before they compile anything, list the
> binaries and say to set `default-run`. `frosh build` MUST build an app
> without any, whose server is in another crate, and `frosh dev` MUST refuse
> it and say why. Both MUST refuse a directory without a package of its own.
> An error about a program that cannot be started MUST name it, with its
> path if it has one, and MUST name the directory to start it in when that
> is what is missing.

> [spec:frosh:req:cli.server-path+1]
> `frosh build` and `frosh dev` MUST take the server from where Cargo says
> that it is, once it is compiled. A build target in Cargo's configuration or
> in the environment gives it another directory.
>
> When the configuration names several targets, `frosh dev` MUST start the
> server for the machine it runs on, whichever Cargo finishes first. When
> that is none of them, it MUST start none, since it cannot tell which would
> run, and MUST name the targets and say how to add this machine. A single
> server MUST be started, whatever it is built for. `frosh build` MUST
> succeed with any targets, and `BuildOutput` MUST have the server for this
> machine if there is one.

> [spec:frosh:req:cli.server-features]
> Cargo leaves out a binary whose `required-features` are not on. When that
> is the server, `frosh build` and `frosh dev` MUST fail before they compile
> anything, and name the feature and where to turn it on.

> [spec:frosh:req:cli.app-package]
> `frosh build` and `frosh dev` MUST build an app that is the root package of
> a workspace, also when its `default-members` leave the app out. They MUST
> compile no other package of the workspace for the browser that the app does
> not depend on.

> [spec:frosh:req:cli.client-name]
> The script that starts an app's WASM module and the module itself MUST be
> `/_frosh/client.js` and `/_frosh/client_bg.wasm` in the manifest and in the
> embedded assets, whatever the app is called. `ClientBootConfig` MUST take
> those and no other file below `/_frosh/` for them.
> `ClientBootConfig::from_build_manifest` MUST warn, as in
> `cli.stale-assets-warning`, when the build that wrote the manifest did not
> use these names.

> [spec:frosh:req:cli.output-dir]
> `frosh build` MUST resolve a relative output directory against the
> directory it was invoked from, for every build step, whatever
> `--project-dir` names.

> [spec:frosh:req:cli.dist-dir]
> A build cannot know where its files are when the server starts, so it MUST
> NOT write a directory for them into the binary. An app that `frosh init`
> made MUST look for its client in `dist/` where it is started, or in the
> directory that the environment variable `DIST_DIR` names. `frosh dev` MUST
> set that for the server it runs. `frosh build` into any other directory
> than the project's `dist/` MUST say how to start the server with it, unless
> the client is embedded.

> [spec:frosh:req:cli.output-dir-guard]
> `frosh build` MUST NOT delete a directory it did not create. Before it
> runs anything it MUST refuse an output directory that contains the
> project, that contains or lies inside one of the project's source
> directories, or whose `assets/` no finished build wrote.

> [spec:frosh:req:cli.staged-output]
> `frosh build` MUST replace the served client assets and their manifest
> only once every client asset has been built, so that a build that fails
> leaves the previous ones complete.

> [spec:frosh:req:cli.single-binary-output+1]
> `frosh build --release --embed` MUST package compiled client WASM/JS
> bundles and `static/` files inside the native server executable so the
> binary deploys standalone with no external runtime dependencies. An app
> that `frosh init` scaffolded MUST do so without further changes. When
> the application does not include the generated assets module, the build
> MUST warn that `--embed` had no effect.

## Smart Dev Server

> [spec:frosh:req:cli.smart-dev-watcher+12]
> `frosh dev` MUST act on every edit made after it starts, including those
> made while it builds, and MUST do no more work than the edit needs:
>
> - A change under `static/` MUST trigger immediate live reload with zero
>   Cargo rebuilds, also while another edit is built, up to the moment at
>   which the new client assets take the place of the old ones. What the
>   app's build script writes in such a build MUST wait for the restart. An
>   edit that is made while the script runs MAY wait with it, unless the file
>   has been edited before when no script ran, or the script only calls
>   `frosh-build` and the file is none that it writes.
> - A Rust edit MUST be compiled for the server and for the browser, with
>   Cargo deciding what is out of date. The hashed client assets MUST be
>   rebuilt when the WASM has changed.
> - Any other edit MUST rebuild the hashed client assets as well, since a
>   JS island or a stylesheet may include the file.
> - A file outside the project MUST count if the app is built from it: every
>   source that Cargo compiled from disk with its manifest, the manifest and
>   lock file of the workspace, and every script that the bundler read for a
>   JS island, also through an import map or a link in `node_modules`, with
>   the import maps and configs that decide where its imports lead, those
>   included that are created while `frosh dev` runs. The
>   packages installed there MUST NOT count. A bundler that cannot list what
>   it read leaves what islands import by a relative path.
> - A directory inside the project MUST NOT be left out for its name when it
>   is in one of the source directories, as `src/routes/dist/` is.
> - A file that git ignores MUST NOT count as an edit, since the app may
>   have written it, unless it is in one of the project's source directories
>   or is an `.env` file.
>
> The server renders islands and names those assets in its pages, so it
> MUST be restarted after either has been rebuilt. Every rebuild MUST
> finish before the browser is told to reload for it. An edit that does
> not build MUST be reported and MUST leave the running server and its
> assets in place, and the next edit that does build MUST make up for it.

> [spec:frosh:req:cli.dev-names]
> `frosh dev` MUST go by the names and directories that the manifests of the
> app and Cargo's configuration have when it builds, also when they have
> changed since it started. When such a build fails, the running server MUST
> stay as it is.

> [spec:frosh:req:cli.dev-outputs]
> What a build writes to the output directory, or to the target and build
> directories that Cargo's configuration names, MUST NOT count as an edit
> under `frosh dev`, wherever these are.

> [spec:frosh:req:cli.dev-shutdown+1]
> The server that `frosh dev` runs MUST end when `frosh dev` does, whatever
> ends it, including a signal sent to `frosh dev` alone and, on Windows,
> the end of its process from outside. It would otherwise keep its port
> from the next one.

> [spec:frosh:req:cli.live-reload]
> While `frosh dev` runs an app, a page the app has shown MUST reload once
> the app can answer with something newer. After a restart, that is when the
> new server answers. The app MUST serve the event stream itself and add the
> script that follows it to every HTML page it answers a page load with:
>
> - pages without islands, and streamed pages before their last boundary;
> - pages with a strict `Content-Security-Policy`, by using the page's nonce
>   and by admitting the script and the stream, and nothing else, where the
>   policy would block them.
>
> Partial responses and HTML that a script fetches MUST be left alone. An
> app that `frosh dev` does not run MUST do none of this.

## Project Scaffolding

> [spec:frosh:req:cli.init+1]
> `frosh init` MUST scaffold a ready-to-develop dual-target Frosh project
> (`Cargo.toml`, `build.rs`, `src/lib.rs`, `src/main.rs`, `src/app.rs`,
> `src/state.rs`, starter `src/routes/` with generated `src/routes/mod.rs`,
> a starter `src/islands/` `#[island]`, `assets/styles.scss`, `static/`,
> and `.gitignore`) so the user can immediately run `frosh dev`,
> `frosh build`, or `cargo test`. It MUST check every path it would write
> before it writes any: if a file, directory, or symlink (dangling or not)
> is already at one of them, it MUST change nothing, list them all, and
> fail. With `--force` it MUST replace the files and symlinks at the paths
> it writes, name each one, and touch nothing else: it MUST NOT replace a
> directory or write through a symlink. An existing `.gitignore` MUST NOT
> count as a conflict: with or without `--force`, it keeps its contents
> and gains only the lines it lacks. A file that appears after the check
> MUST NOT be overwritten, and a failure half way MUST report what was and
> was not written. A relative `--frosh-path` MUST be resolved against the
> directory `frosh init` was invoked from.

> [spec:frosh:req:cli.init-pinned-source]
> `frosh init` MUST write frosh dependencies that name one fixed source,
> never a moving branch: the commit the CLI was built from and the
> repository it was fetched from. It MUST NOT write a commit that the new
> app may be unable to fetch. A CLI built from a checkout that has local
> edits, or whose commit is not on a branch of the public repository, MUST
> write path dependencies on that checkout and say so. When there is
> neither a published commit nor such a checkout, `frosh init` MUST write
> nothing and ask for `--frosh-path`.

> [spec:frosh:req:cli.init-first-build+2]
> The `Cargo.toml` that `frosh init` writes MUST have Cargo optimize the
> crates that generate the highlighting grammars, in debug and in release
> builds, since running them unoptimized can double the time of the first
> build. It MUST NOT name a crate that a new app does not depend on, and
> MUST NOT optimize every build script and procedural macro, which takes
> more CPU time than it saves.
>
> Cargo ignores the profiles of a workspace member and warns about them in
> every build. For an app that would be one, `frosh init` MUST write none,
> and MUST name the `Cargo.toml` of the workspace root and print the lines
> that it lacks. These include `resolver = "3"` where Cargo would take
> version 1 of its resolver, which builds crates for the browser with the
> features that they have on the server.

> [spec:frosh:req:cli.init-loopback]
> A scaffolded server MUST listen on `127.0.0.1` unless the `HOST`
> environment variable names another address, and MUST log the address it
> listens on.

## Build Script Helper & Target Cfgs

> [spec:frosh:req:cli.build-helper]
> `frosh-build` MUST provide a one-line `frosh_build::build()` entrypoint
> (and customizable `Builder`) for user `build.rs` scripts that
> automatically discovers Rust/JS islands, generates island registries and
> manifests into `OUT_DIR`, compiles default SCSS entrypoints when present,
> emits rerun directives, and configures `cargo::rustc-check-cfg` and
> `cargo::rustc-cfg` for `browser` (on `wasm32`) and `server` (otherwise)
> so applications can use `#[cfg(browser)]`, `#[cfg(server)]`, and
> `cfg!(browser)` cleanly without `target_arch` boilerplate.

> [spec:frosh:req:cli.generated-cfgs]
> Code that `frosh-build` and the `frosh` CLI generate into an application
> (the routes module, the island registry, and the `include_islands!`
> expansion) MUST gate server-only items with `#[cfg(server)]` and
> browser-only items with `#[cfg(browser)]`, and MUST NOT gate them on
> `target_arch`.

> [spec:frosh:req:cli.generated-names]
> The Rust and JavaScript that `frosh-build` and the `frosh` CLI generate,
> and the directives they give Cargo, MUST be correct whatever a project's
> files and directories are called. A module named after a keyword MUST be
> spelled as a raw identifier, and an import as its bundler reads it.
> Where nothing correct can be written, generation MUST fail and name the
> file: an island whose path is no Rust module path, a watched path with a
> line break, or a `state` in `Cargo.toml` that is no Rust type.

> [spec:frosh:req:cli.source-links]
> Scans of `routes/`, `islands/`, `js_islands/`, `assets/` and `static/`
> MUST follow symbolic links, ignore a link that leads nowhere, and fail,
> naming the link, when one leads to a directory that it lies in.

> [spec:frosh:req:cli.embedded-assets-cfg]
> `frosh_build::build()` MUST declare the `frosh_embedded_assets` cfg and
> rebuild when `FROSH_EMBEDDED_ASSETS` changes, and MUST set
> `cargo::rustc-cfg=frosh_embedded_assets` for a native build when
> `FROSH_EMBEDDED_ASSETS` is set, so an application can include the
> generated module under `#[cfg(frosh_embedded_assets)]` and still build
> without `--embed`.

> [spec:frosh:req:cli.guard-cargo-build+1]
> `frosh build` and `frosh dev` MUST set `FROSH_CLI` on every `cargo`
> invocation they spawn, and `frosh_build::build()` MUST reject direct
> `cargo build` / `cargo run` invocations early with a clear `cargo::error`
> instructing the user to run `frosh build` or `frosh dev`, while
> continuing to allow `cargo check`, `cargo test`, `cargo clippy`, and
> `rust-analyzer` without extra configuration. It MUST recognise the
> nearest `cargo` above it when a `rustc` wrapper starts the build script
> from a process of its own.

> [spec:frosh:req:cli.stale-assets-warning+4]
> Cargo reuses a build script's result, so `cargo build` after `cargo
> check` passes the guard. `frosh build` and `frosh dev` MUST therefore
> record in the manifest what the islands were built from:
>
> - each Rust file in an island folder, and each module of the crate, or of
>   another one that Cargo has from disk, that the code of one refers to,
>   directly or not, if it was compiled for the browser. A name in the root
>   of a crate leads to what it stands for there, and to all that an item is
>   made of;
> - each JS island and what the bundler reads for it, except for installed
>   packages.
>
> `ClientBootConfig::from_build_manifest` MUST warn when the server starts
> if the manifest is missing, if the code in one of these files has
> changed, or if an island folder has a file that the build did not know,
> and say to use `frosh build` or `frosh dev`. The warning MUST reach
> standard error in an application without a `tracing` subscriber.
>
> A client can be moved after it was built, as from `--out-dir` to `dist/`.
> The warning MUST then compare it with the project that the server is
> started in, if the client was built from that, and MUST NOT appear when
> what it was built from is not found.
>
> One that is wrong teaches people to ignore it, so it MUST go by contents
> and not by dates, MUST ignore white space and lines that are only a
> comment, and MUST NOT mention a file that is not there or that islands
> have not been found to use.
