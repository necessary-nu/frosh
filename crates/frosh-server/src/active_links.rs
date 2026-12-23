use std::borrow::Cow;

use frosh_core::head::decode_attr;
use frosh_core::html_scan::{Edits, Token, Tokens};
use url::Url;

use crate::request_path::{is_path_byte, normalized};

/// `comparablePath` in `js/runtime.js` finds the same paths equal.
fn comparable_path(path: &str) -> String {
    match normalized(path).trim_end_matches('/') {
        "" => "/".to_owned(),
        path => path.to_owned(),
    }
}

/// The path that a link on `page` leads to, or `None` if it names a site or a
/// place on the page. `linkPath` in `js/runtime.js` answers the same.
fn link_path<'a>(href: &'a str, page: &Url) -> Option<Cow<'a, str>> {
    let path = href.split(['?', '#']).next().unwrap_or_default();
    let is_plain = path.bytes().all(|byte| is_path_byte(byte) && byte != b'&');
    if is_plain && path.starts_with('/') && !path.starts_with("//") && !path.contains("/.") {
        let path = path.trim_end_matches('/');
        return Some(Cow::Borrowed(if path.is_empty() { "/" } else { path }));
    }
    let href = decode_attr(href);
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') || Url::parse(href).is_ok() {
        return None;
    }
    let target = page.join(href).ok()?;
    (target.origin() == page.origin()).then(|| Cow::Owned(comparable_path(target.path())))
}

fn is_ancestor(link_path: &str, current_path: &str) -> bool {
    if link_path == current_path {
        return false;
    }
    if link_path == "/" {
        return current_path != "/";
    }
    current_path
        .strip_prefix(link_path)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Marks the links that lead to `current_path`, the path in the address bar, and
/// to what lies above it.
// [spec:frosh:req:partials.indicator-and-active-links+2]
// [spec:frosh:req:partials.ancestor-aria-current]
pub fn mark_active_links(html: &str, current_path: &str) -> String {
    write_link_marks(html, current_path).unwrap_or_else(|| html.to_owned())
}

pub fn mark_active_links_owned(html: String, current_path: &str) -> String {
    if !html.contains("<a") && !html.contains("<A") {
        return html;
    }
    write_link_marks(&html, current_path).unwrap_or(html)
}

// [spec:frosh:req:ssr.html-scanning]
fn write_link_marks(html: &str, current_path: &str) -> Option<String> {
    let mut page = Url::parse("http://page.invalid").expect("a URL");
    page.set_path(current_path.split(['?', '#']).next().unwrap_or_default());
    let current = comparable_path(page.path());
    let mut edits = Edits::new(html);
    for token in Tokens::new(html) {
        let Token::Open(tag) = token else {
            continue;
        };
        if !tag.is("a") {
            continue;
        }
        let Some(target) = tag
            .attr("href")
            .and_then(|href| link_path(href.value, &page))
        else {
            continue;
        };
        let marks = if target == current {
            [("data-current", "true"), ("aria-current", "page")]
        } else if is_ancestor(&target, &current) {
            [("data-ancestor", "true"), ("aria-current", "true")]
        } else {
            continue;
        };
        for (name, value) in marks {
            if tag.attr(name).is_none() {
                let out = edits.replace(tag.attrs_end..tag.attrs_end);
                for part in [" ", name, "=\"", value, "\""] {
                    out.push_str(part);
                }
            }
        }
    }
    edits.finish()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use dioxus::prelude::*;
    use frosh_core::{Partial, serde_json};
    use poem::Endpoint;

    use crate::security::received_request;
    use crate::{App, Context, FsRoute, FsRouter, RenderOptions};

    // [spec:frosh:req:partials.indicator-and-active-links+2/test]
    // [spec:frosh:req:partials.ancestor-aria-current/test]
    #[test]
    fn links_compare_as_the_browser_resolves_them() -> Result<(), String> {
        const CASES: &str = include_str!("../../../js/active_links.json");

        struct Report {
            marks: Vec<(String, String, Option<String>)>,
            beside_a_base: String,
        }

        fn produce() -> Report {
            type Links = BTreeMap<String, Option<String>>;
            let cases: BTreeMap<String, Links> = serde_json::from_str(CASES).unwrap();
            let mut marks = Vec::new();
            for (page, links) in cases {
                for (href, mark) in links {
                    let escaped = href.replace('&', "&#38;").replace('\'', "&#39;");
                    let marked =
                        super::mark_active_links(&format!("<a href=\"{escaped}\">"), &page);
                    let expected = match mark.as_deref() {
                        Some("page") => " data-current=\"true\" aria-current=\"page\"",
                        Some(_) => " data-ancestor=\"true\" aria-current=\"true\"",
                        None => "",
                    };
                    let expected = format!("<a href=\"{escaped}\"{expected}>");
                    let wrong = (marked != expected).then_some(marked);
                    marks.push((page.clone(), href, wrong));
                }
            }
            let html = "<base href=\"/app/\"><a href=\"post\">";
            Report {
                marks,
                beside_a_base: super::mark_active_links(html, "/app/blog/post"),
            }
        }

        fn assert_report(
            Report {
                marks,
                beside_a_base,
            }: Report,
        ) -> Result<(), String> {
            // As `updateActiveLinks` does, which works on parts of the page too.
            if !beside_a_base.contains("aria-current=\"page\"") {
                return Err(format!("`<base>` counts on one side only: {beside_a_base}"));
            }
            match marks.iter().find(|(_, _, wrong)| wrong.is_some()) {
                Some((page, href, wrong)) => Err(format!("{href:?} on {page}: {wrong:?}")),
                None if marks.len() < 30 => Err(format!("too few cases: {}", marks.len())),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.indicator-and-active-links+2/test]
    #[tokio::test]
    async fn links_compare_with_the_path_the_browser_requested() -> Result<(), String> {
        struct Report {
            marks: Vec<(String, Vec<String>)>,
        }

        /// Names what each link was marked as.
        fn marks_in(html: &str) -> Vec<String> {
            let links = html.split("<a ").skip(1);
            links
                .map(|link| {
                    let link = link.split("</a>").next().unwrap();
                    let text = link.rsplit('>').next().unwrap();
                    let mark = ["page", "true"]
                        .into_iter()
                        .find(|mark| link.contains(&format!("aria-current=\"{mark}\"")));
                    format!("{text}:{}", mark.unwrap_or("-"))
                })
                .collect()
        }

        fn links() -> Element {
            rsx! {
                Partial { name: "main",
                    a { href: "/app/shop/cart", "full" }
                    a { href: "/app/shop", "parent" }
                    a { href: "/cart", "stripped" }
                    a { href: "/shop/cart", "mount" }
                }
            }
        }

        /// Every way to answer `/app/shop/cart` with the links.
        fn apps() -> Vec<(&'static str, App<()>)> {
            let site = || App::<()>::new().base_path("/app");
            let shop = |shop: App<()>| site().mount_app("/shop", shop);
            let page = FsRoute::page("/shop/cart", |_ctx| async { links() });
            vec![
                (
                    "a handler",
                    shop(App::new().get("/cart", |ctx| async move { ctx.render(links()) })),
                ),
                (
                    "a page in a layout",
                    shop(
                        App::new()
                            .rsx_layout(|_ctx, page| rsx! { nav { {page} } })
                            .page("/cart", |_ctx| async { links() }),
                    ),
                ),
                (
                    "a boundary",
                    shop(App::new().get("/cart", |ctx| async move {
                        ctx.render_stream(|suspense| {
                            let links = suspense.boundary(rsx! { "..." }, async { links() });
                            rsx! { Partial { name: "main", {links} } }
                        })
                    })),
                ),
                (
                    "the outer app's file route",
                    shop(App::new()).fs_routes(FsRouter::default().route(page)),
                ),
                (
                    "an error page",
                    shop(
                        App::new().not_found(|ctx: Context<()>| async move { ctx.render(links()) }),
                    ),
                ),
                (
                    "a route that middleware chose",
                    site()
                        .use_middleware(|mut ctx| async move {
                            *ctx.req_mut().uri_mut() = "/app/cart-v2".parse().unwrap();
                            ctx.next().await
                        })
                        .get("/cart-v2", |ctx| async move { ctx.render(links()) }),
                ),
            ]
        }

        async fn produce() -> Report {
            const PATH: &str = "/app/shop/cart";
            let mut marks = Vec::new();
            for partial in ["false", "true"] {
                for (case, app) in apps() {
                    let head = poem::http::Request::builder().uri(PATH);
                    let head = head.header("Frosh-Partial", partial);
                    let request = received_request(head, None, ());
                    let response = app.into_endpoint().get_response(request).await;
                    let html = response.into_body().into_string().await.unwrap();
                    marks.push((format!("{case}, partial: {partial}"), marks_in(&html)));
                }
                let preview = App::<()>::new().get("/preview", |ctx| async move {
                    let options = RenderOptions::default().current_path(format!("{PATH}?draft=1"));
                    ctx.render_with(links(), options)
                });
                for (case, path, app) in [
                    ("in process", PATH, apps().remove(0).1),
                    ("a path the page names", "/preview", preview),
                ] {
                    let client = app.test_client();
                    let request = client.get(path).header("Frosh-Partial", partial);
                    let html = request.send().await.0.into_body().into_string().await;
                    let case = format!("{case}, partial: {partial}");
                    marks.push((case, marks_in(&html.unwrap())));
                }
            }
            Report { marks }
        }

        fn assert_report(Report { marks }: Report) -> Result<(), String> {
            for (case, marks) in marks {
                if marks != ["full:page", "parent:true", "stripped:-", "mount:-"] {
                    return Err(format!("{case}: {marks:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.indicator-and-active-links+2/test]
    // [spec:frosh:req:partials.ancestor-aria-current/test]
    #[tokio::test]
    async fn ssr_marks_current_and_ancestor_active_links() {
        let client = App::<()>::new()
            .get("/blog/rust-ssr", |ctx| async move {
                ctx.render(rsx! {
                    nav {
                        a { href: "/", "Home" }
                        a { href: "/blog", "Blog" }
                        a { href: "/blog/rust-ssr", "Current" }
                        a { href: "/blog/other", "Other" }
                        a { href: "https://external.example/blog/rust-ssr", "Ext" }
                    }
                })
            })
            .test_client();

        let res = client.get("/blog/rust-ssr").send().await;
        res.assert_status_is_ok();
        let html = res.0.into_body().into_string().await.unwrap();

        assert!(
            html.contains("<a href=\"/\" data-ancestor=\"true\" aria-current=\"true\">Home</a>")
        );
        assert!(
            html.contains(
                "<a href=\"/blog\" data-ancestor=\"true\" aria-current=\"true\">Blog</a>"
            )
        );
        assert!(html.contains(
            "<a href=\"/blog/rust-ssr\" data-current=\"true\" aria-current=\"page\">Current</a>"
        ));
        assert!(html.contains("<a href=\"/blog/other\">Other</a>"));
        assert!(html.contains("<a href=\"https://external.example/blog/rust-ssr\">Ext</a>"));
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn active_links_keep_quoted_and_raw_text_inert() -> Result<(), String> {
        struct Report {
            links: Vec<(String, String)>,
        }

        fn produce() -> Report {
            const TEXT: [&str; 6] = [
                "<script>s = '<a href=\"/x\">'</script>",
                "<!-- <a href=\"/x\"> -->",
                "<textarea><a href=\"/x\"></textarea>",
                "<p title='<a href=\"/x\">'>",
                "<a data-href=\"/x\">X</a><abbr href=\"/x\">",
                "<a href=\"/x\"",
            ];
            const LINKS: [(&str, &str); 6] = [
                (
                    "<a href=\"/x\" title=\"a > b <img src=q onerror=alert(1)>\">X</a>",
                    "<a href=\"/x\" title=\"a > b <img src=q onerror=alert(1)>\"@>X</a>",
                ),
                (
                    "<A title='href=\"/no\"' HREF='/x' download >X</A>",
                    "<A title='href=\"/no\"' HREF='/x' download@ >X</A>",
                ),
                ("<a href=/x/>X</a>", "<a href=/x/@>X</a>"),
                ("<a href=\"/x\"/>", "<a href=\"/x\"@/>"),
                ("<a href=/x title=>X</a>", "<a href=/x@ title=>X</a>"),
                (
                    "<a href=\"/x\" title=\"aria-current=\" data-current=no>X</a>",
                    "<a href=\"/x\" title=\"aria-current=\" data-current=no aria-current=\"page\">X</a>",
                ),
            ];
            let links = LINKS
                .into_iter()
                .chain(TEXT.map(|html| (html, html)))
                .map(|(html, expected)| {
                    (
                        super::mark_active_links(html, "/x"),
                        expected.replace('@', " data-current=\"true\" aria-current=\"page\""),
                    )
                })
                .collect();
            Report { links }
        }

        fn assert_report(Report { links }: Report) -> Result<(), String> {
            for (found, expected) in links {
                if found != expected {
                    return Err(format!("expected {expected}\n     got {found}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
