# File-Based Routing

## Route Tree Scanner

> [spec:frosh:syn:routing.file-conventions]
> Under `routes/**`, `index.rs` maps to the folder root, `[name].rs` maps
> to a dynamic segment, `[...name].rs` maps to a named catch-all segment,
> `(group)/` groups files without adding a URL segment, and `_app.rs`,
> `_layout.rs`, `_middleware.rs`, and `_error.rs` denote framework
> convention modules.

> [spec:frosh:req:routing.codegen-determinism]
> `frosh-build` MUST scan `routes/**` at build time, emit
> `cargo:rerun-if-changed` directives covering the route directory tree,
> and generate a deterministic compiled route manifest with no runtime
> filesystem discovery.

> [spec:frosh:req:routing.middleware-forms+1]
> `_middleware.rs` MUST accept either a single middleware function or a
> sequence (array, slice or `Vec`) of middleware functions, returned by an
> exported `middleware` or `middlewares` function, executing them
> left-to-right from outermost ancestor directory to innermost directory.

> [spec:frosh:req:routing.convention-exports]
> The generated router MUST apply what each `_app.rs` (`app_wrapper`),
> `_layout.rs` (`layout`), `_middleware.rs` (`middleware` or `middlewares`)
> and `_error.rs` (`error`) exports, whether the name is a function, a
> constant or a `pub use`. Generation MUST fail, naming the file, what it
> exports and what is accepted, when such a file exports none of its names
> or both middleware names, when any other file exports one of them, and
> when a file or directory is misnamed so that it would not be read
> (`_middlewares.rs`, or `_middleware/` without `_middleware.rs`).

## Typed Dispatch & Precedence

> [spec:frosh:req:routing.typed-params]
> Each discovered route with dynamic or catch-all segments MUST generate
> a strongly typed `Params` struct populated from matched URL segments
> (`[slug]` to `params.slug`, `[...path]` to `params.path`).

> [spec:frosh:req:routing.generated-names]
> The generated module MUST compile whatever routes it is generated for. A
> parameter named after a Rust keyword is a raw identifier (`r#type`), and
> `Params` structs of different routes have different names: where two would
> be equal, the later in route order names its kind of parameter
> (`RoutesDocsSlugAllParams`) or ends in a number. Generation MUST fail,
> naming the file, for a parameter that no field can be named after and for
> a name used twice in one URL.

> [spec:frosh:sem:routing.specificity]
> Route resolution matches static segments before dynamic `[name]`
> segments and dynamic segments before catch-all `[...name]` segments.
> Route groups `(group)` inherit ancestor `_layout`, `_middleware`, and
> `_error` scopes without altering the matched URL path.

> [spec:frosh:req:routing.catch-all-suffix]
> A catch-all segment followed by others (`[...path]/edit.rs`) MUST match
> only a path that ends in what follows it, and bind the segments before
> that, at least one and no more than it has to.

> [spec:frosh:req:routing.path-matching+1]
> `App` MUST give middleware, routes and handlers one spelling of a request
> path, percent-escaped only where RFC 3986 requires it and in upper case,
> so that no other spelling of a path reaches a route past a middleware that
> compares it. File routes and routes registered on an `App` MUST match that
> path segment by segment, whichever way the text of their pattern is
> escaped. An escaped slash MUST NOT separate segments, and stays `%2F` in a
> parameter that can hold several of them: a catch-all or a regular
> expression. A path with an empty, `.` or `..` segment MUST match no route.
> `FsRouter` ignores one trailing slash; in a registered route it is part of
> the pattern, except as `app.trailing-slashes` says.

> [spec:frosh:req:routing.auto-get-and-methods]
> A route module defining only a page component MUST register `GET` (with
> automatic `HEAD` fallback). A route defining method handlers MUST
> dispatch registered methods and return `405 Method Not Allowed` with an
> `Allow` header routed through the nearest `_error.rs` for unregistered
> methods.

> [spec:frosh:req:routing.route-exports]
> A route file's `page`, `get`, `head`, `post`, `put`, `patch`, `delete` and
> `config` exports MUST all reach the router, whatever Rust form exports
> them. `config` MUST make the route's pages skip the app wrapper or the
> inherited layouts as its `RouteConfig` says, leaving error pages wrapped.
> No route file may be left out in silence: generation MUST fail, naming the
> file, when it exports no handler, when it exports a public async function
> or an HTTP method that the router would not call, when it answers the same
> URLs as another file, and when it is a `mod.rs` below the routes root.
> When a macro or a glob hides a file's exports from the generator, a
> handler among them MUST fail to compile.

## Unmatched URLs

> [spec:frosh:req:routing.unmatched-errors]
> When no route of an `App` matches a URL, the deepest routes directory
> whose pattern matches the start of its path MUST answer: the middleware
> in scope there runs, and the `_error` handler in scope there receives a
> `404` error and renders within that directory's layouts. A route group
> has no URL of its own and MUST NOT count as such a directory.
> `App::not_found`, when set, MUST answer in place of these directories.
> In a mounted sub-app they rank with its `not_found` handler (see
> `app.mount-fallthrough`). `FsRouter::boundary` registers a directory,
> and `frosh-build` MUST register each one whose files change what an
> unmatched URL gets.

## Auto-Generated Router Wiring

> [spec:frosh:req:routing.auto-router-codegen]
> `frosh-build` MUST inspect discovered `routes/` convention modules
> (`_app`, `_layout`, `_middleware`, `_error`, and page/method handlers)
> and generate a ready-to-mount `build_fs_router()` function that binds
> every discovered route, middleware stack, layout, and error boundary
> onto `FsRouter` without manual per-route registration.

## Optional Route Segments

> [spec:frosh:req:routing.optional-segments]
> `frosh-build` and `FsRouter` MUST support `[[name]]` optional dynamic
> route segments on both directories and leaf files (represented as
> `:name?` in URL patterns), matching requests whether the segment is
> present or omitted, binding `Option<String>` in generated `Params`
> structs, and ranking specificity as static before required dynamic
> before optional dynamic before catch-all.

## Generated Routes Module

> [spec:frosh:req:routing.generated-module+1]
> `frosh-build` and the `frosh` CLI (`frosh gen`, `frosh dev`, `frosh build`)
> MUST generate a portable `routes/mod.rs` (under `src/routes/` or `routes/`)
> using strictly relative `#[path = "..."]` declarations, deterministic
> readable Rust module identifiers, `ROUTE_MANIFEST`, and `build_fs_router()`
> configured from `[package.metadata.frosh]` `state` (defaulting to `()`) and
> from nowhere else, so that all of these commands write the same module. They
> MUST write the file only when contents change, so that `rust-analyzer`
> resolves every route file with zero absolute paths.

> [spec:frosh:req:routing.generated-format]
> The generated `routes/mod.rs` MUST have the layout that `cargo fmt` gives
> it in that project, with the project's edition and `rustfmt.toml`, so
> that neither command rewrites what the other wrote. Where rustfmt cannot
> run, the module MUST still be written, and a file that differs from it in
> nothing but layout MUST be left as it is.
