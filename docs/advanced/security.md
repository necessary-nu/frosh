# Security Middleware

Frosh ships built-in, zero-boilerplate security middleware modeled on Fresh 2's built-in plugins. Register any combination on `App<S>` using `.with(...)`.

## CORS (`cors`)

```rust,fragment
use frosh::poem::http::Method;

let app = App::<AppState>::new().with(cors(
    CorsConfig::default()
        .allow_origin("https://app.example.com")
        .allow_methods([Method::GET, Method::POST])
        .allow_headers(["content-type", "authorization"])
        .expose_headers(["x-request-id"])
        .max_age(3600)
        .allow_credentials(true),
));
```

A listed origin gets its preflight `OPTIONS` requests answered and `Access-Control-Allow-*` headers on every response, errors included. `Vary: Origin` is added so that caches keep the responses apart.

- With no `allow_origin`, no other site gets access. `allow_origin("*")` lets every site read responses that need no credentials.
- Requests from other origins, your own pages included, are served normally, only without CORS headers: the browser then keeps the response from the page that asked. CORS does not stop a request from being carried out; [`csrf`](#csrf-protection-csrf) does.
- Without `allow_methods`, preflights allow `GET`, `HEAD`, `POST`, `PUT`, `PATCH` and `DELETE`; without `allow_headers`, any header the browser asks for. Preflights are cached for a day unless `max_age` says otherwise.
- `cors` panics while the app is being built if the configuration cannot work: `allow_credentials(true)` without naming each trusted site, an origin with a path, upper case or a `*.` pattern, or an invalid header name.

## Content Security Policy (`csp`)

Supports per-request cryptographic nonces via the `{nonce}` placeholder:

```rust,fragment
let app = App::<AppState>::new().with(csp(
    CspConfig::new(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' 'nonce-{nonce}'; style-src 'self' 'unsafe-inline'",
    )
    .report_only(false),
));
```

- The policy may span several lines; it is sent on one. `csp` panics while the app is being built if the policy contains a character that headers cannot carry, such as a curly quote.
- Every request receives a fresh nonce accessible via `ctx.csp_nonce()`.
- Policies add up. When a mounted sub-app, or a second `csp` with `.report_only(true)`, has its own policy, the browser gets all of them with the same nonce, and enforces each one. A sub-app can therefore tighten the outer app's policy but not loosen it.
- Frosh automatically injects `nonce="..."` into its own WASM/JS boot scripts and streaming SSR swap scripts.
- Include `'wasm-unsafe-eval'` in `script-src` when serving pages with Rust/WASM islands.

## HTML from Your Users

Text in RSX is always escaped. When you render HTML that a user wrote, with `dangerous_inner_html` or from Markdown that allows raw HTML, sanitise it first. Frosh does not sanitise it for you.

Remove `<script>` elements, event handler attributes and `javascript:` URLs, as for any page. Your sanitiser may keep `id` attributes, `<template>` elements, comments and `data-*` attributes. Frosh knows its own islands, slots, `<Partial>` regions and `<Head>` elements from HTML that only looks like them. In such HTML it renames its attributes, for example `data-frosh-island` to `data-user-frosh-island`, and puts a space into comments like `<!--frosh-partial:...-->`.

This covers what a page, a layout or an island renders on the server, and the strings that you put into `app_wrapper(|inner| ...)`, `layout(|inner| ...)` and `ctx.render_html`. To write a region or head elements around a page, use the `Partial` and `Head` components in `rsx_app_wrapper` or `rsx_layout`. In the browser, Frosh knows which nodes the server sent, and takes nothing for its own that an island or a script puts on the page later, not even a copy.

It does not cover HTML that a script of yours inserts while the page is still loading, before Frosh has started. Remove `data-frosh-*` attributes and comments from it.

A click or another event on such HTML in an island reaches only the handlers of the elements around it, whatever attributes the HTML has.

## CSRF Protection (`csrf`)

Protects state-changing requests (every method but `GET`, `HEAD`, `OPTIONS` and `TRACE`) via `Origin` / `Sec-Fetch-Site` verification and optional double-submit tokens:

```rust,fragment
let app = App::<AppState>::new().with(csrf(
    CsrfConfig::default()
        .allow_origin("https://example.com")
        .require_token(true),
));
```

Then put a `CsrfInput` with `ctx.csrf_token()` into each form. [HTML Forms](../concepts/forms-and-data-fetching.md#html-forms--csrf-protection) has a complete route.

With `require_token(true)`, the token is read from the `x-csrf-token` header or, without that header, from the `<CsrfInput>` field of a urlencoded or multipart form. Only the first 1 MiB of the body is searched, so put `<CsrfInput>` before file inputs and long text fields. Your handler still receives the whole body.

The token cookie is set on the first response that is not offered to shared caches (`Cache-Control: public` or `s-maxage`), since a cache would hand one visitor's token to everyone. For the same reason, do not mark a page that shows a token as public.

`ctx.csrf_token()` is a masked copy of what the cookie holds. Its text differs in every response, so the size of a compressed page that also echoes user input cannot reveal it. All of a visitor's tokens stay valid for as long as their cookie does, in every tab and on every server behind a load balancer. In your own tests, take the `Cookie` to send from `Set-Cookie`: the token of a page does not work in its place.

On a site that is only served over HTTPS, you can give the cookie a `__Host-` prefix. Browsers then refuse to let another subdomain set it, which matters if you `allow_origin` one:

```rust,fragment
let app = App::<AppState>::new().with(csrf(CsrfConfig {
    cookie_name: "__Host-csrf".to_owned(),
    ..CsrfConfig::default()
}));
```

Browsers drop such a cookie on plain HTTP; Chrome makes an exception for `localhost`. After a change of name, every visitor gets a new cookie, and forms they already have open fail once.

## IP CIDR Filtering (`ip_filter`) & Proxy Trust

Restrict access by IPv4/IPv6 CIDR ranges with `IpFilterConfig` and `IpNet`:

```rust,fragment
let filter = IpFilterConfig::default()
    .allow("10.0.0.0/8".parse::<IpNet>().unwrap())
    .deny("10.0.0.42/32".parse::<IpNet>().unwrap());

let app = App::<AppState>::new()
    .trust_proxies(["10.0.1.0/29".parse::<IpNet>().unwrap()]) // Where your reverse proxies are
    .with(ip_filter(filter));
```

- IPv4 rules also cover IPv4 clients of a dual-stack listener such as `[::]:8000`, which arrive as `::ffff:a.b.c.d`. IPv6 rules, `::/0` included, match IPv6 clients only.
- A client whose address is unknown gets `403`, even from a filter that only denies. That happens on a Unix socket without `trust_proxy(true)`, and in `test_client()` requests, which have no peer address. In tests, use `trust_proxy(true)` and send an `X-Forwarded-For` header.

Behind a reverse proxy, every request comes from the proxy's address. `ctx.info()` takes the client's address and scheme from the headers the proxy adds, if you say whose headers to believe:

| | Headers are believed from | Addresses skipped as proxies |
| --- | --- | --- |
| `trust_proxies([...])` | peers in the networks you name | those in the networks you name |
| `trust_proxy(true)` | every peer | all private, loopback, link-local and carrier-grade NAT (`100.64.0.0/10`) ones |

Prefer `trust_proxies`, and name your proxies as narrowly as you can. With `trust_proxy(true)`, anyone who can reach the server without the proxy can claim any address, and so can a client that itself has a private address. It is the one to use when the proxy connects over a Unix socket, which has no address to name.

- `X-Forwarded-For` and `Forwarded` are read from right to left, over all their lines, and the first address that is not skipped is the client's, or the rightmost one if all are skipped.
- The address is unknown (`None`) if a proxy recorded something other than an address, or if the two headers name different clients. Have your proxy remove the header it does not write, or any client can make its own address unknown by sending it.
- A mounted app uses the client address and scheme its outer app resolved, so the setting belongs on the outermost app.

## Trailing-Slash Canonicalization (`trailing_slashes`)

Enforce consistent URLs with permanent (`308`) or custom redirects:

```rust,fragment
let app = App::<AppState>::new().with(
    trailing_slashes(TrailingSlash::Always)
        .skip_files(true)         // Do not append `/` to `/styles.css` or `/favicon.svg`
        .exclude_prefix("/api/"), // Leave API routes untouched
);
```

Choose `TrailingSlash::Always` (`/about/`), `TrailingSlash::Never` (`/about`), and another status with `.with_status(StatusCode::MOVED_PERMANENTLY)`. Register routes in either form: `.get("/about", ...)` answers `/about/` under `Always`, and the handler sees the URL the browser shows. Paths that the middleware leaves alone, such as those under an excluded prefix, match only the form you registered. In a mounted sub-app, prefixes are matched against the path inside the mount, and redirects keep the mount prefix.
