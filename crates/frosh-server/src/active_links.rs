use std::borrow::Cow;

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

fn extract_href(tag: &str) -> Option<&str> {
    let needle = "href=\"";
    let bytes = tag.as_bytes();
    let mut pos = 0;
    while let Some(rel) = tag[pos..].find(needle) {
        let abs = pos + rel;
        let boundary_ok = abs == 0 || bytes[abs - 1].is_ascii_whitespace();
        if !boundary_ok {
            pos = abs + needle.len();
            continue;
        }
        let val_start = abs + needle.len();
        let rel_end = tag[val_start..].find('"')?;
        return Some(&tag[val_start..val_start + rel_end]);
    }
    None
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

fn write_tag_with_attrs(out: &mut String, tag: &str, attrs: &[&str]) {
    if let Some(prefix) = tag.strip_suffix("/>") {
        out.push_str(prefix);
        for attr in attrs {
            out.push_str(attr);
        }
        out.push_str("/>");
    } else if let Some(prefix) = tag.strip_suffix('>') {
        out.push_str(prefix);
        for attr in attrs {
            out.push_str(attr);
        }
        out.push('>');
    } else {
        out.push_str(tag);
    }
}

// [spec:frosh:req:partials.indicator-and-active-links]
// [spec:frosh:req:partials.ancestor-aria-current]
pub fn mark_active_links(html: &str, current_path: &str) -> String {
    if !html.contains("<a") {
        return html.to_owned();
    }
    mark_active_links_inner(html, current_path)
}

pub fn mark_active_links_owned(html: String, current_path: &str) -> String {
    if !html.contains("<a") {
        return html;
    }
    mark_active_links_inner(&html, current_path)
}

fn mark_active_links_inner(html: &str, current_path: &str) -> String {
    let current = normalize_pathname(current_path);
    let mut out = String::with_capacity(html.len() + 64);
    let mut pos = 0;

    while let Some(rel_start) = html[pos..].find("<a") {
        let start = pos + rel_start;
        let after = start + 2;
        let valid_tag = html
            .as_bytes()
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>');
        if !valid_tag {
            out.push_str(&html[pos..after]);
            pos = after;
            continue;
        }
        let Some(rel_end) = html[start..].find('>') else {
            break;
        };
        let end = start + rel_end + 1;
        out.push_str(&html[pos..start]);
        let tag = &html[start..end];

        if let Some(href) = extract_href(tag)
            && is_local_href(href)
        {
            let target = normalize_pathname(href);
            if target == current {
                let mut attrs = ["", ""];
                let mut n = 0;
                if !tag.contains("data-current=") {
                    attrs[n] = " data-current=\"true\"";
                    n += 1;
                }
                if !tag.contains("aria-current=") {
                    attrs[n] = " aria-current=\"page\"";
                    n += 1;
                }
                write_tag_with_attrs(&mut out, tag, &attrs[..n]);
            } else if is_ancestor(&target, &current) {
                let mut attrs = ["", ""];
                let mut n = 0;
                if !tag.contains("data-ancestor=") {
                    attrs[n] = " data-ancestor=\"true\"";
                    n += 1;
                }
                if !tag.contains("aria-current=") {
                    attrs[n] = " aria-current=\"true\"";
                    n += 1;
                }
                write_tag_with_attrs(&mut out, tag, &attrs[..n]);
            } else {
                out.push_str(tag);
            }
        } else {
            out.push_str(tag);
        }

        pos = end;
    }

    out.push_str(&html[pos..]);
    out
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
}
