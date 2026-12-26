use std::ops::Range;
use std::str::FromStr;

use dioxus::prelude::*;

use crate::html_scan::{Token, Tokens};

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

// [spec:frosh:syn:partials.marker-format+1]
#[component]
pub fn Partial(name: String, #[props(default)] mode: PartialMode, children: Element) -> Element {
    if name.is_empty() {
        #[cfg(not(target_arch = "wasm32"))]
        tracing::error!("a Partial needs a name; client navigation cannot replace this one");
        return children;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let [start, end] = if crate::signal_hub::has_live_signals() {
        [rsx! { template {} }, rsx! { template {} }]
    } else {
        use crate::markers::Marker;
        let mode = mode.as_str();
        [
            rsx! { Marker { name: "partial:{name}:{mode}" } },
            rsx! { Marker { name: "/partial" } },
        ]
    };
    // Hydration needs a node for each comment of the server's.
    #[cfg(target_arch = "wasm32")]
    let [start, end] = [rsx! { template {} }, rsx! { template {} }];
    rsx! {
        {start}
        {children}
        {end}
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartialRegion {
    pub name: String,
    pub mode: PartialMode,
    pub inner_html: String,
    pub raw_html: String,
}

pub(crate) const OPEN_COMMENT: &str = "frosh-partial:";
pub(crate) const CLOSE_COMMENT: &str = "/frosh-partial";

struct OpenRegion<'a> {
    name: &'a str,
    mode: PartialMode,
    span: Range<usize>,
    open_inside: usize,
}

// [spec:frosh:syn:partials.marker-format+1]
// [spec:frosh:req:ssr.html-scanning]
pub fn parse_partial_regions(html: &str) -> Result<Vec<PartialRegion>, String> {
    let mut regions = Vec::new();
    let mut open: Option<OpenRegion<'_>> = None;
    for token in Tokens::new(html) {
        let Token::Comment { text, span } = token else {
            continue;
        };
        if let Some(spec) = text.strip_prefix(OPEN_COMMENT) {
            if let Some(region) = &mut open {
                region.open_inside += 1;
                continue;
            }
            let Some((name, mode)) = spec.rsplit_once(':') else {
                return Err(format!("malformed partial header `{spec}`"));
            };
            if name.is_empty() {
                return Err("empty partial name".to_owned());
            }
            open = Some(OpenRegion {
                name,
                mode: PartialMode::from_str(mode)?,
                span,
                open_inside: 0,
            });
        } else if text == CLOSE_COMMENT {
            match open.take() {
                None => return Err(format!("unexpected closing <!--{CLOSE_COMMENT}-->")),
                Some(mut region) if region.open_inside > 0 => {
                    region.open_inside -= 1;
                    open = Some(region);
                }
                Some(region) => regions.push(PartialRegion {
                    name: region.name.to_owned(),
                    mode: region.mode,
                    inner_html: html[region.span.end..span.start].to_owned(),
                    raw_html: html[region.span.start..span.end].to_owned(),
                }),
            }
        }
    }
    match open {
        Some(region) => Err(format!("unclosed partial `{}`", region.name)),
        None => Ok(regions),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;

    use super::{Partial, PartialMode, PartialProps, PartialRegion, parse_partial_regions};
    use crate::island::{collect_islands, render_element};

    // [spec:frosh:syn:partials.marker-format+1/test]
    #[test]
    fn unnamed_partials_are_plain_content() -> Result<(), String> {
        struct Report {
            html: String,
            regions: Result<usize, String>,
        }

        fn produce() -> Report {
            let partial = |name: &str| {
                Partial(PartialProps {
                    name: name.to_owned(),
                    mode: PartialMode::Replace,
                    children: rsx! { i { "{name}" } },
                })
            };
            // Called before the page renders, as an app's own functions may.
            let [unnamed, named] = ["", "named"].map(partial);
            let page = collect_islands(|| render_element(rsx! { {unnamed} {named} }));
            Report {
                regions: parse_partial_regions(&page.html).map(|regions| regions.len()),
                html: page.html,
            }
        }

        fn assert_report(Report { html, regions }: Report) -> Result<(), String> {
            if regions? != 1 || !html.starts_with("<i></i><!--frosh-partial:named:") {
                return Err(format!("expected content, then one region: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:syn:partials.marker-format+1/test]
    #[test]
    fn partial_marker_corpus_handles_modes_nesting_and_errors() {
        let page = rsx! {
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
        };
        let materialized = collect_islands(|| render_element(page)).html;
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

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn partial_regions_are_only_read_from_markup() -> Result<(), String> {
        struct Report {
            regions: Result<Vec<PartialRegion>, String>,
        }

        fn produce() -> Report {
            Report {
                regions: parse_partial_regions(concat!(
                    "<script>'<!--/frosh-partial-->'</script>",
                    "<!--frosh-partial:a:replace--><p title='<!--/frosh-partial-->'>x</p>",
                    "<!--/frosh-partial-->",
                )),
            }
        }

        fn assert_report(Report { regions }: Report) -> Result<(), String> {
            let inner: Vec<_> = regions?
                .into_iter()
                .map(|region| region.inner_html)
                .collect();
            if inner != ["<p title='<!--/frosh-partial-->'>x</p>"] {
                return Err(format!("unexpected regions: {inner:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:syn:partials.marker-format+1/test]
    #[test]
    fn partial_names_may_contain_colons() -> Result<(), String> {
        struct Report {
            region: PartialRegion,
        }

        fn produce() -> Report {
            let page = rsx! {
                Partial { name: "comment:42", mode: PartialMode::Append, p { "text" } }
            };
            let page = collect_islands(|| render_element(page));
            let mut regions = parse_partial_regions(&page.html).unwrap();
            Report {
                region: regions.remove(0),
            }
        }

        fn assert_report(Report { region }: Report) -> Result<(), String> {
            if region.name != "comment:42" || region.mode != PartialMode::Append {
                return Err(format!("the mode follows the last colon: {region:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
