use dioxus::prelude::*;

use crate::html_scan::{Edits, Token, Tokens};

// [spec:frosh:req:ssr.context-layouts]
#[component]
pub fn Document(
    #[props(into, default)] lang: Option<String>,
    #[props(into, default)] dir: Option<String>,
    #[props(into, default)] class: Option<String>,
    children: Element,
) -> Element {
    rsx! {
        frosh-html {
            lang: lang,
            dir: dir,
            class: class,
            {children}
        }
    }
}

const DOCUMENT_TAG: &str = "frosh-html";

// [spec:frosh:req:ssr.html-scanning]
pub fn unwrap_document_element(html: String) -> String {
    if !html.contains(DOCUMENT_TAG) {
        return html;
    }
    let mut tokens = Tokens::new(&html);
    let Some(open) = tokens.find_map(|token| match token {
        Token::Open(tag) if tag.is(DOCUMENT_TAG) => Some(tag),
        _ => None,
    }) else {
        return html;
    };
    let mut edits = Edits::new(&html);
    edits
        .replace(open.start..open.attrs_start)
        .push_str("<!DOCTYPE html><html");
    if let Some(close) = tokens.close_of(open) {
        edits.replace(close.start..close.end).push_str("</html>");
    }
    edits.finish().unwrap_or(html)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::unwrap_document_element;

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn document_unwraps_only_its_own_element() -> Result<(), String> {
        struct Report {
            pages: Vec<(String, &'static str)>,
        }

        fn produce() -> Report {
            let pages = [
                (
                    "<frosh-html-demo>d</frosh-html-demo>",
                    "<frosh-html-demo>d</frosh-html-demo>",
                ),
                (
                    "<!-- <frosh-html> --><p title='</frosh-html>'>p</p>",
                    "<!-- <frosh-html> --><p title='</frosh-html>'>p</p>",
                ),
                (
                    "<frosh-html lang=\"en\"><script>'</frosh-html>'</script></frosh-html>",
                    "<!DOCTYPE html><html lang=\"en\"><script>'</frosh-html>'</script></html>",
                ),
            ]
            .map(|(page, expected)| (unwrap_document_element(page.to_owned()), expected))
            .to_vec();
            Report { pages }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for (found, expected) in pages {
                if found != expected {
                    return Err(format!("expected {expected}\n     got {found}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
