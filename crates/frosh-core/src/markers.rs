//! Tells what frosh writes into HTML from the same text in an app's raw HTML.
//!
//! A component that stands for more than its own elements renders a marker,
//! which carries the token of the render it belongs to. Once everything is
//! rendered, `island::collect_islands` puts the real markup in place of the
//! markers, and takes the names in this module from all other markup.

use std::fmt::Display;

use dioxus::prelude::*;

use crate::html_scan::{Edits, Token, Tokens};
use crate::partial::{CLOSE_COMMENT, OPEN_COMMENT};

/// A random number that raw HTML cannot contain, because it is made after the
/// HTML was written.
#[derive(Clone, Copy, Debug)]
pub struct RenderToken(u64);

impl Default for RenderToken {
    fn default() -> Self {
        Self(getrandom::u64().expect("OS CSPRNG unavailable"))
    }
}

// [spec:frosh:req:security.forged-markers+1]
impl RenderToken {
    pub fn sign(self, name: impl Display) -> String {
        format!("{name}-{:016x}", self.0)
    }

    pub fn read(self, signed: &str) -> Option<&str> {
        let (name, token) = signed.rsplit_once('-')?;
        (u64::from_str_radix(token, 16) == Ok(self.0)).then_some(name)
    }
}

pub(crate) const MARKER_ATTR: &str = "data-frosh-marker";

/// A component of its own, because it must read the token while the page
/// renders: an app can call `Partial` or `Head` as a function before that.
#[component]
pub(crate) fn Marker(
    #[props(into)] name: String,
    #[props(default)] lang: Option<String>,
    #[props(default)] dir: Option<String>,
    #[props(default)] class: Option<String>,
) -> Element {
    let signed = crate::island::sign_marker(&name);
    rsx! {
        template { "data-frosh-marker": signed, lang, dir, class }
    }
}

/// What the server, `js/runtime.js` and the WASM module find islands and their
/// data by.
const OWN_ATTRS: [&str; 8] = [
    "data-frosh-client-head",
    "data-frosh-head-delta",
    "data-frosh-id",
    "data-frosh-island",
    "data-frosh-js-id",
    "data-frosh-js-island",
    "data-frosh-slot",
    "data-frosh-slot-target",
];

/// What they find the regions of a page, the elements of its head and the
/// fallbacks in an island by.
pub(crate) fn is_own_comment(text: &str) -> bool {
    const COMMENTS: [&str; 5] = [
        "frosh-head",
        "/frosh-head",
        "frosh-island-head",
        "frosh-fallback",
        "/frosh-fallback",
    ];
    text.starts_with(OPEN_COMMENT) || text == CLOSE_COMMENT || COMMENTS.contains(&text)
}

/// Where something can be put into the names that only frosh may write, so that
/// they are others. Taking an attribute out instead could join what stands
/// around it into another attribute.
fn own_names(token: &Token<'_>) -> Vec<usize> {
    match token {
        Token::Open(tag) => tag
            .attrs()
            .filter(|attr| {
                let mut own_attrs = OWN_ATTRS.iter();
                own_attrs.any(|own| attr.name.eq_ignore_ascii_case(own))
            })
            .map(|attr| attr.start + "data-".len())
            .collect(),
        Token::Comment { text, span } if is_own_comment(text) => vec![span.start + "<!--".len()],
        _ => Vec::new(),
    }
}

// [spec:frosh:req:security.forged-markers+1]
pub(crate) fn disarm(token: &Token<'_>, edits: &mut Edits<'_>) {
    let addition = match token {
        Token::Comment { .. } => " ",
        _ => "user-",
    };
    for at in own_names(token) {
        edits.replace(at..at).push_str(addition);
    }
}

// [spec:frosh:req:security.forged-markers+1]
pub fn disarm_html(html: String) -> String {
    let mut edits = Edits::new(&html);
    for token in Tokens::new(&html) {
        disarm(&token, &mut edits);
    }
    edits.finish().unwrap_or(html)
}

/// Has `wrap` put an app's HTML around `html`, which frosh rendered, and
/// disarms what `wrap` added. A number that is made for the call tells the two
/// apart meanwhile.
// [spec:frosh:req:security.forged-markers+1]
pub fn wrap_html(html: String, wrap: impl FnOnce(String) -> String) -> String {
    let seal = RenderToken::default().sign("frosh");
    let mut edits = Edits::new(&html);
    for token in Tokens::new(&html) {
        for at in own_names(&token) {
            edits.replace(at..at).push_str(&seal);
        }
    }
    let Some(sealed) = edits.finish() else {
        return disarm_html(wrap(html));
    };
    // Also where the app has made text of the markup.
    disarm_html(wrap(sealed)).replace(&seal, "")
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;

    use super::{Marker, MarkerProps, RenderToken};
    use crate::island::{collect_islands, render_element};

    // [spec:frosh:req:security.forged-markers+1/test]
    #[test]
    fn markers_count_only_in_their_own_render() -> Result<(), String> {
        struct Report {
            own: String,
            replayed: String,
            read_back: Option<String>,
            read_by_another: bool,
        }

        fn marker() -> Element {
            Marker(MarkerProps {
                name: "partial:a-b:replace".to_owned(),
                lang: None,
                dir: None,
                class: None,
            })
        }

        fn produce() -> Report {
            let mut signed = String::new();
            let own = collect_islands(|| {
                signed = render_element(marker());
                signed.clone()
            });
            let token = RenderToken::default();
            let name = token.sign("a-b");
            Report {
                own: own.html,
                replayed: collect_islands(|| signed).html,
                read_back: token.read(&name).map(ToOwned::to_owned),
                read_by_another: RenderToken::default().read(&name).is_some(),
            }
        }

        fn assert_report(
            Report {
                own,
                replayed,
                read_back,
                read_by_another,
            }: Report,
        ) -> Result<(), String> {
            if own != "<!--frosh-partial:a-b:replace-->" {
                return Err(format!("the marker was not read: {own}"));
            }
            if !replayed.starts_with("<template data-frosh-marker=\"partial:a-b:replace-") {
                return Err(format!("a marker from another render was read: {replayed}"));
            }
            if read_back.as_deref() != Some("a-b") || read_by_another {
                return Err(format!("{read_back:?}, by another: {read_by_another}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
