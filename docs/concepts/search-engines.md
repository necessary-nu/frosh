# Search Engines & Crawlers

## The Site's Address

Canonical links, link previews and sitemaps need full URLs. `ctx.absolute_url(...)` makes one from a path:

```rust,fragment
rsx! {
    Head {
        link { rel: "canonical", href: ctx.absolute_url("/contact") }
        meta { property: "og:url", content: ctx.absolute_url("/contact") }
    }
}
```

`ctx.origin()` returns the part in front of the path, such as `https://example.com`. By default both use the scheme and host of the request, so they work on `localhost` without any setup. For a live site, name the address:

```rust,fragment
let app = App::<AppState>::new().origin("https://example.com");
```

- **One address for search engines.** A site that also answers at `www.example.com` would otherwise tell visitors there that this is its main address.
- **`https` behind a proxy.** A proxy that takes `https` passes the request on as `http`. Without `App::origin`, you have to [trust the proxy](../advanced/security.md#ip-cidr-filtering-ip_filter--proxy-trust) to get `https` URLs.
- **Requests without a host.** `ctx.origin()` is then `None`, and `ctx.absolute_url("/contact")` is `/contact`. Requests from `App::test_client()` have no host unless you add the header.

`ctx.absolute_url(...)` adds the [base path](routing.md#base-path) as `ctx.asset(...)` does. Apps mounted in another use the outer app's address.

## `robots.txt`

`App::robots` answers `/robots.txt`, which says what crawlers may fetch:

```rust,fragment
let app = App::<AppState>::new().robots(
    Robots::allow_all()
        .disallow("/admin")
        .agents(["GPTBot", "CCBot"], |bots| bots.disallow("/")),
);
```

This is the file it makes:

```text
User-agent: *
Disallow: /admin

User-agent: GPTBot
User-agent: CCBot
Disallow: /
```

- **A crawler follows one group.** `GPTBot` reads the rules for `GPTBot` and none of those for everyone. Repeat a rule that should hold for both.
- **The longest matching rule wins.** With `.disallow("/admin").allow("/admin/help")`, crawlers may fetch `/admin/help`.
- **`Robots::disallow_all()`** asks every crawler to stay away, which suits a staging site.
- **It is a request and not a lock.** Anyone can still fetch the pages, and can read in the file which ones you listed. Protect what is private with a login.

The app does not start with a rule that crawlers would misread, such as a path without its leading `/`. It does not start either if it has a [base path](routing.md#base-path) or is mounted in another app, because crawlers only look at the root of a site.

A `static/robots.txt` is served in place of what `App::robots` makes. Delete it when you switch.
