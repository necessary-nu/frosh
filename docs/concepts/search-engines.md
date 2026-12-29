# Search Engines & Crawlers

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
