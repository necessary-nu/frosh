# Static Files & Asset Fingerprinting

## Static Directory Serving

> [spec:frosh:req:assets.static-serving+1]
> `static_files()` middleware MUST serve files under `static/` from the
> application root with inferred MIME types, streaming disk reads, strong
> or weak `ETag` headers, and `If-None-Match` (`304 Not Modified`)
> responses. It MUST NOT open a file outside that directory, whether a
> path leads there through `..`, an encoding of it, an absolute path or a
> symbolic link. It MUST pass such a path on to the next handler, as it
> does any other path that names no file it can serve.

> [spec:frosh:req:assets.one-path]
> `static_files()` MUST serve a file under one path only, so that nothing
> gets past a middleware that compares paths: its name on disk or in the
> embedded assets, in the spelling of `routing.path-matching`, with no
> escape of a character that needs none, no empty, `.` or `..` segment and
> no trailing slash. An escaped slash or backslash MUST match no file, and
> neither MUST a name in another case, whatever the file system accepts.
> Apart from that, `assets.directory-index` gives an `index.html` the path
> of its directory.

> [spec:frosh:req:assets.published-files]
> `frosh build` MUST publish what `static_files()` would serve from
> `static/`, and nothing else. It MUST fail, naming the file, for a
> symbolic link that leads out of the directory and for a name with a
> backslash, which no URL can hold.

> [spec:frosh:req:assets.single-binary-embed]
> When built with embedded assets enabled, `static_files()` MUST serve
> `static/` files and compiled client island and runtime assets directly
> from the executable with identical `ETag` and caching headers.

> [spec:frosh:req:assets.directory-index]
> As in Fresh, a request for a non-root path naming a directory, with no
> trailing slash, MUST be served that directory's `index.html` by
> `static_files()`, from disk and from embedded assets alike. A path with a
> trailing slash, and the root `/`, MUST NOT be served an `index.html`;
> they fall through to the routes.

> [spec:frosh:req:assets.matching-siblings]
> `static_files()` MUST decode a precompressed sibling once and ignore it
> when the result is not the content of its file, on disk and embedded.

> [spec:frosh:req:assets.disk-reads]
> The length, hash and body of a response from disk MUST come from one open
> file, whatever takes its place on disk meanwhile. When that file is
> written to before its body is sent, the response MUST fail rather than
> end as if it were complete. `static_files()` MUST hash a version of a
> file once, however many requests need it at the same time, and MUST
> bound the number of hashes it remembers.

> [spec:frosh:req:assets.range-requests]
> `static_files()` MUST answer a `GET` for a single byte range with `206`,
> `Content-Range` and those bytes of the file, from disk and embedded, and
> a range outside the file with `416`. It MUST offer `Accept-Ranges: bytes`
> on uncompressed files only, and MUST NOT take a range from a compressed
> sibling. A failed `If-Range`, an invalid range or several ranges MUST get
> the whole file, and `If-None-Match` MUST decide before the range.

> [spec:frosh:req:assets.precompressed]
> `static_files()` MUST serve a file's precompressed sibling
> (`<path>.br` or `<path>.gz`, on disk or embedded) when the request
> accepts that encoding, preferring the request's order and brotli on a
> tie, with the original `Content-Type`, the matching `Content-Encoding`,
> `Vary: Accept-Encoding` and a strong `ETag` distinct per encoding.
> `frosh build --release` MUST write brotli (quality 11) and gzip
> siblings for compressible assets of at least 1 KiB when they are
> smaller than the asset, record them in the build manifest, and embed
> them under `--embed`.

## Asset Fingerprinting & Auto-Lock

> [spec:frosh:req:assets.url-helpers]
> `asset(path)` and `asset_srcset(srcset)` MUST append a content-hash
> query parameter (`?__frosh=<hash>`) for files present in `static/`.
> When a request to `static_files()` carries the matching `?__frosh` hash,
> the response MUST include
> `Cache-Control: public, max-age=31536000, immutable`.

> [spec:frosh:req:assets.locked-files]
> `AssetManifest::from_dir` MUST hash the files that `static_files()` serves
> from the directory, under the paths they have there. It MUST leave out
> symbolic links that lead out of the directory, to nothing, or to a
> directory they lie in, without failing for the other files.

> [spec:frosh:req:assets.hashed-names]
> When the file name in a request to `static_files()` has the content hash
> of the served file as one of its dot-separated parts, as in the
> `app.<hash>.js` that `frosh build` writes, the response MUST include
> `Cache-Control: public, max-age=31536000, immutable`. No other hash may
> bring that header: neither one in the requested name or query that is not
> the hash of the served content, nor one found only in the name of the
> file a symbolic link leads to.

> [spec:frosh:req:assets.chunk-names]
> `frosh build` MUST add its content hash to the name of every JavaScript
> file that bundled islands share or load later, and MUST update the
> modules that import it, so that `assets.hashed-names` applies to it.

> [spec:frosh:req:assets.srcset-candidates]
> `asset_srcset(srcset)` and the rewriting of `srcset` attributes MUST find
> the URLs of the candidates as the HTML standard does, in which a comma
> inside a URL is part of it, and MUST leave everything else in the value
> as it was.

> [spec:frosh:req:assets.dev-fingerprints]
> While `frosh dev` runs the app, the URLs that `asset` and `asset_srcset`
> give MUST follow the files in the static directory: an edited file MUST
> get a new URL without a restart, since browsers keep the old one for a
> year. An app that `frosh dev` does not run MUST NOT look at the files
> again.

> [spec:frosh:req:assets.auto-img-lock]
> During SSR, Frosh MUST rewrite `<img src>` and `srcset` attributes
> targeting `static/` files to their fingerprinted asset URLs unless the
> element carries the `data-frosh-disable-lock` attribute.

## SCSS Compilation

> [spec:frosh:req:assets.scss-compile]
> `frosh-build` and `frosh build` MUST support compiling SCSS entrypoints
> (resolving `@use` and `@import` partials from configured load paths via
> `grass`) into CSS output files included in the fingerprinted asset
> manifest, with deterministic `cargo:rerun-if-changed` tracking across
> partial directories.

> [spec:frosh:req:assets.scss-errors]
> When an SCSS entrypoint cannot be read or compiled, the build MUST fail
> with an error that names it.
