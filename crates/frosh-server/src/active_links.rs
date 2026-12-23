use std::borrow::Cow;

use frosh_core::html_scan::{Edits, Token, Tokens};

fn normalize_pathname(path: &str) -> Cow<'_, str> {
    let without_frag = path.split('#').next().unwrap_or("");
    let without_query = without_frag.split('?').next().unwrap_or("");
    if without_query.is_empty() || without_query == "/" {
        return Cow::Borrowed("/");
    }
    let trimmed = without_query.trim_end_matches('/');
    if trimmed.is_empty() {
        Cow::Borrowed("/")
    } else if trimmed.starts_with('/') {
        Cow::Borrowed(trimmed)
    } else {
        Cow::Owned(format!("/{trimmed}"))
    }
}

fn is_local_href(href: &str) -> bool {
    !href.is_empty()
        && !href.starts_with('#')
        && !href.starts_with("http://")
        && !href.starts_with("https://")
        && !href.starts_with("//")
        && !href.starts_with("mailto:")
        && !href.starts_with("tel:")
        && !href.starts_with("javascript:")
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

// [spec:frosh:req:partials.indicator-and-active-links]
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
    let current = normalize_pathname(current_path);
    let mut edits = Edits::new(html);
    for token in Tokens::new(html) {
        let Token::Open(tag) = token else {
            continue;
        };
        if !tag.is("a") {
            continue;
        }
        let Some(href) = tag.attr("href").map(|attr| attr.value) else {
            continue;
        };
        if !is_local_href(href) {
            continue;
        }
        let target = normalize_pathname(href);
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
    use dioxus::prelude::*;

    use crate::App;

    // [spec:frosh:req:partials.indicator-and-active-links/test]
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
