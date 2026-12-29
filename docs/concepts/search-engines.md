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

## Sitemap

`App::sitemap` answers `/sitemap.xml` with the pages that the router knows:

```rust,fragment
let app = App::<AppState>::new()
    .origin("https://example.com")
    .robots(Robots::allow_all())
    .sitemap(Sitemap::new())
    .fs_routes(build_fs_router());
```

It lists every page whose path has no parameters to fill in: file routes with a `page`, paths registered with `App::page`, and the pages of mounted apps. `/robots.txt` names the sitemap, so search engines find it.

These stay out:

- routes without a page, such as an API;
- routes that skip the app wrapper, because they are often only [part of a page](partials.md);
- pages that `Robots` disallows for every crawler;
- routes with `skip_sitemap: true` in their [`RouteConfig`](routing.md#route-configuration-routeconfig). Use it for a page that says `noindex`, or that only makes sense after another, such as a thank-you page.

### Pages with Parameters

The router cannot know which posts a blog has. A route file lists its own paths by exporting `sitemap`:

```rust
// src/routes/blog/[slug].rs
use frosh::prelude::*;

use crate::state::AppState;

pub async fn page(ctx: Context<AppState>) -> Element {
    let slug = ctx.param("slug").unwrap_or_default().to_owned();
    rsx! { h1 { "{slug}" } }
}

pub async fn sitemap(_ctx: Context<AppState>) -> Vec<String> {
    let slugs = ["hello-world", "second-post"];
    slugs.iter().map(|slug| format!("/blog/{slug}")).collect()
}
```

- It runs for each request of the sitemap, so it can ask a database. Return a `Result` if that can fail: the sitemap then answers with the error and never leaves pages out in silence.
- Paths start with `/`, without the base path. In a mounted app they are the paths that the app itself sees.
- What it returns takes the place of the route's own path. A page that skips the app wrapper and belongs in the sitemap can list itself this way.

In an `FsRouter` of your own, use `FsRoute::with_sitemap(...)`.

Search engines read at most 50,000 URLs from one file. Frosh logs a warning when a sitemap has more.

### Translations

If the language of a page depends on the URL but is not a route of its own, name the languages and say how their URLs look:

```rust,fragment
let sitemap = Sitemap::new()
    .languages(["en", "sv", "nb"], |path, language| format!("{path}?lang={language}"));
```

The sitemap then lists `/about`, `/about?lang=en`, `/about?lang=sv` and `/about?lang=nb`, and tells search engines that they are the same page in different languages. `/about` itself is the one for speakers of any other language.

Every page of the app gets these URLs. A site with a route per language, such as `/sv/about`, has them in its sitemap already and does not need this.
