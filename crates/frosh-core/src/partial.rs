use std::str::FromStr;

use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PartialMode {
    #[default]
    Replace,
    Append,
    Prepend,
}

impl PartialMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Append => "append",
            Self::Prepend => "prepend",
        }
    }
}

impl FromStr for PartialMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "replace" => Ok(Self::Replace),
            "append" => Ok(Self::Append),
            "prepend" => Ok(Self::Prepend),
            other => Err(format!("invalid partial mode `{other}`")),
        }
    }
}

// [spec:frosh:syn:partials.marker-format]
#[component]
pub fn Partial(name: String, #[props(default)] mode: PartialMode, children: Element) -> Element {
    let spec = format!("{name}:{}", mode.as_str());
    rsx! {
        template { "data-frosh-partial-open": "{spec}" }
        {children}
        template { "data-frosh-partial-close": "1" }
    }
}

const PARTIAL_TPL_COMMON: &str = "<template data-frosh-partial-";
const OPEN_TPL_PREFIX: &str = "<template data-frosh-partial-open=\"";
const OPEN_TPL_SUFFIX: &str = "\"></template>";
const CLOSE_TPL: &str = "<template data-frosh-partial-close=\"1\"></template>";

// [spec:frosh:syn:partials.marker-format]
pub fn materialize_partial_markers(html: &str) -> String {
    if !html.contains(PARTIAL_TPL_COMMON) {
        return html.to_owned();
    }
    materialize_partial_markers_inner(html)
}

pub fn materialize_partial_markers_owned(html: String) -> String {
    if !html.contains(PARTIAL_TPL_COMMON) {
        return html;
    }
    materialize_partial_markers_inner(&html)
}

fn materialize_partial_markers_inner(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut pos = 0;
    while let Some(rel) = html[pos..].find(PARTIAL_TPL_COMMON) {
        let start = pos + rel;
        out.push_str(&html[pos..start]);
        let rest = &html[start..];
        if let Some(after_open) = rest.strip_prefix(OPEN_TPL_PREFIX)
            && let Some(rel_end) = after_open.find(OPEN_TPL_SUFFIX)
        {
            out.push_str("<!--frosh-partial:");
            out.push_str(&after_open[..rel_end]);
            out.push_str("-->");
            pos = start + OPEN_TPL_PREFIX.len() + rel_end + OPEN_TPL_SUFFIX.len();
        } else if rest.starts_with(CLOSE_TPL) {
            out.push_str("<!--/frosh-partial-->");
            pos = start + CLOSE_TPL.len();
        } else {
            out.push_str(PARTIAL_TPL_COMMON);
            pos = start + PARTIAL_TPL_COMMON.len();
        }
    }
    out.push_str(&html[pos..]);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartialRegion {
    pub name: String,
    pub mode: PartialMode,
    pub inner_html: String,
    pub raw_html: String,
}

const COMMENT_OPEN_PREFIX: &str = "<!--frosh-partial:";
const COMMENT_CLOSE: &str = "<!--/frosh-partial-->";

// [spec:frosh:syn:partials.marker-format]
pub fn parse_partial_regions(html: &str) -> Result<Vec<PartialRegion>, String> {
    let mut regions = Vec::new();
    let mut pos = 0;

    while pos < html.len() {
        let next_open = html[pos..].find(COMMENT_OPEN_PREFIX).map(|i| pos + i);
        let next_close = html[pos..].find(COMMENT_CLOSE).map(|i| pos + i);

        match (next_open, next_close) {
            (None, None) => break,
            (None, Some(_)) => return Err("unexpected closing <!--/frosh-partial-->".to_owned()),
            (Some(o), Some(c)) if c < o => {
                return Err("unexpected closing <!--/frosh-partial--> before open".to_owned());
            }
            (Some(open_start), _) => {
                let spec_start = open_start + COMMENT_OPEN_PREFIX.len();
                let Some(rel_gt) = html[spec_start..].find("-->") else {
                    return Err("unterminated <!--frosh-partial: comment".to_owned());
                };
                let spec = &html[spec_start..spec_start + rel_gt];
                let Some((name, mode_str)) = spec.split_once(':') else {
                    return Err(format!("malformed partial header `{spec}`"));
                };
                if name.is_empty() {
                    return Err("empty partial name".to_owned());
                }
                let mode = PartialMode::from_str(mode_str)?;
                let inner_start = spec_start + rel_gt + 3;

                let mut depth = 1usize;
                let mut scan = inner_start;
                let mut close_start = None;
                while depth > 0 && scan < html.len() {
                    let o = html[scan..].find(COMMENT_OPEN_PREFIX).map(|i| scan + i);
                    let c = html[scan..].find(COMMENT_CLOSE).map(|i| scan + i);
                    match (o, c) {
                        (Some(oi), Some(ci)) if oi < ci => {
                            let Some(end_o) = html[oi..].find("-->") else {
                                return Err("unterminated nested partial open".to_owned());
                            };
                            depth += 1;
                            scan = oi + end_o + 3;
                        }
                        (_, Some(ci)) => {
                            depth -= 1;
                            if depth == 0 {
                                close_start = Some(ci);
                            }
                            scan = ci + COMMENT_CLOSE.len();
                        }
                        (_, None) => {
                            return Err(format!("unclosed partial `{name}`"));
                        }
                    }
                }

                let Some(close_idx) = close_start else {
                    return Err(format!("unclosed partial `{name}`"));
                };
                let raw_end = close_idx + COMMENT_CLOSE.len();
                regions.push(PartialRegion {
                    name: name.to_owned(),
                    mode,
                    inner_html: html[inner_start..close_idx].to_owned(),
                    raw_html: html[open_start..raw_end].to_owned(),
                });
                pos = raw_end;
            }
        }
    }

    Ok(regions)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;

    use super::{Partial, PartialMode, materialize_partial_markers, parse_partial_regions};

    // [spec:frosh:syn:partials.marker-format/test]
    #[test]
    fn partial_marker_corpus_handles_modes_nesting_and_errors() {
        let html = dioxus_ssr::render_element(rsx! {
            div {
                Partial { name: "main".to_owned(),
                    p { "default-replace" }
                }
                Partial { name: "feed".to_owned(), mode: PartialMode::Append,
                    li { "item-2" }
                }
                Partial { name: "alerts".to_owned(), mode: PartialMode::Prepend,
                    span { "new-alert" }
                }
            }
        });
        let materialized = materialize_partial_markers(&html);
        assert!(materialized.contains(
            "<!--frosh-partial:main:replace--><p>default-replace</p><!--/frosh-partial-->"
        ));
        assert!(
            materialized
                .contains("<!--frosh-partial:feed:append--><li>item-2</li><!--/frosh-partial-->")
        );
        assert!(materialized.contains(
            "<!--frosh-partial:alerts:prepend--><span>new-alert</span><!--/frosh-partial-->"
        ));

        let parsed = parse_partial_regions(&materialized).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "main");
        assert_eq!(parsed[0].mode, PartialMode::Replace);
        assert_eq!(parsed[1].mode, PartialMode::Append);
        assert_eq!(parsed[2].mode, PartialMode::Prepend);

        let nested = "<!--frosh-partial:outer:replace--><div><!--frosh-partial:inner:append--><p>in</p><!--/frosh-partial--></div><!--/frosh-partial-->";
        let outer = parse_partial_regions(nested).unwrap();
        assert_eq!(outer.len(), 1);
        assert_eq!(outer[0].name, "outer");
        let inner = parse_partial_regions(&outer[0].inner_html).unwrap();
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].name, "inner");

        for bad in [
            "<!--frosh-partial:main:replace--><p>unclosed</p>",
            "<!--/frosh-partial-->",
            "<!--frosh-partial:main:bogus--><!--/frosh-partial-->",
            "<!--frosh-partial::replace--><!--/frosh-partial-->",
            "<!--frosh-partial:malformed--><!--/frosh-partial-->",
        ] {
            assert!(
                parse_partial_regions(bad).is_err(),
                "expected err for {bad}"
            );
        }
    }
}
