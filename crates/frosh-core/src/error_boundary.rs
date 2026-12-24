//! Shows the fallback of an `ErrorBoundary` in a page that is rendered once.
//!
//! Dioxus shows it by itself, but by then the islands and slots of what failed
//! are in the state of the page. So the tree is rendered anew, and a boundary
//! that took an error has it from the start.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use dioxus::dioxus_vdom::{CapturedError, provide_create_error_boundary};
use dioxus::prelude::*;

/// Finds a boundary again in the next render: whether it is in the fallback of
/// the boundary around it, and its number there, after the path of that one. The
/// outermost is the one Dioxus adds.
type Path = Vec<(bool, usize)>;

struct Boundary {
    path: Path,
    errors: ErrorContext,
    inner_counts: [usize; 2],
}

#[derive(Default)]
struct Render {
    taken: TakenErrors,
    boundaries: Vec<Boundary>,
}

#[derive(Clone, Copy)]
struct BoundaryIndex(usize);

/// Runs in the scope of the boundary.
fn create_boundary() -> ErrorContext {
    let render = consume_context::<Rc<RefCell<Render>>>();
    let mut render = render.borrow_mut();
    let mut path = Path::new();
    if let Some(BoundaryIndex(outer)) = try_consume_context() {
        let outer = &mut render.boundaries[outer];
        let is_in_fallback = outer.errors.error().is_some();
        let count = &mut outer.inner_counts[usize::from(is_in_fallback)];
        path.clone_from(&outer.path);
        path.push((is_in_fallback, *count));
        *count += 1;
    }
    let errors = ErrorContext::new(render.taken.0.get(&path).cloned());
    provide_context(BoundaryIndex(render.boundaries.len()));
    render.boundaries.push(Boundary {
        path,
        errors: errors.clone(),
        inner_counts: [0; 2],
    });
    errors
}

#[derive(Default)]
pub(crate) struct TakenErrors(BTreeMap<Path, CapturedError>);

impl TakenErrors {
    /// Renders with the errors that boundaries took in the render before.
    // [spec:frosh:req:ssr.error-boundaries+1]
    pub(crate) fn rebuild(vdom: &mut VirtualDom, taken: Self) -> Self {
        let render = Rc::new(RefCell::new(Render {
            taken,
            boundaries: Vec::new(),
        }));
        vdom.in_scope(ScopeId::ROOT, || {
            provide_context(Rc::clone(&render));
            provide_create_error_boundary(create_boundary);
        });
        vdom.rebuild_in_place();
        let boundaries = render.take().boundaries.into_iter();
        Self(
            boundaries
                .filter_map(|it| Some((it.path, it.errors.error()?)))
                .collect(),
        )
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The error that no boundary of the page took.
    pub(crate) fn untaken(&mut self) -> Option<CapturedError> {
        self.0.remove(&Path::new())
    }

    pub(crate) fn into_errors(self) -> impl Iterator<Item = CapturedError> {
        self.0.into_values()
    }
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;
    use serde_json::json;

    use crate::island::{
        CollectedRender, collect_islands, inject_state_script, render_element,
        render_island_boundary,
    };
    use crate::js_island::{JsIsland, JsIslandProps};
    use crate::slot::{Slot, SlotView, SlotViewProps};
    use crate::{Head, IslandSignal};

    #[component]
    fn Failing(#[props(default = "x")] error: &'static str) -> Element {
        Err(std::io::Error::other(error))?
    }

    /// An island that shows its label, or fails if it has none.
    #[component]
    fn Label(#[props(default)] text: String, #[props(default)] slot: Option<Slot>) -> Element {
        let size = IslandSignal::named(format!("size of {text}"), text.len());
        let wire = json!({ "size": size, "slot": slot });
        render_island_boundary("Label", None, None, wire, text, |text: String| {
            if text.is_empty() {
                Err(std::io::Error::other("no text"))?;
            }
            rsx! { b { "{text}" } }
        })
    }

    #[component]
    fn Guard(children: Element) -> Element {
        rsx! {
            ErrorBoundary {
                handle_error: |errors: ErrorContext| {
                    let error = errors.error().map_or_else(String::new, |error| error.to_string());
                    rsx! { i { "{error}" } }
                },
                {children}
            }
        }
    }

    #[component]
    fn FailingFallback(children: Element) -> Element {
        rsx! {
            ErrorBoundary { handle_error: |_| rsx! { Failing { error: "y" } }, {children} }
        }
    }

    #[component]
    fn PassesOn(children: Element) -> Element {
        rsx! {
            ErrorBoundary {
                handle_error: |errors: ErrorContext| Err(errors.error().unwrap().into()),
                {children}
            }
        }
    }

    #[component]
    fn Endless() -> Element {
        rsx! {
            ErrorBoundary { handle_error: |_| rsx! { Endless {} }, Failing {} }
        }
    }

    fn render(element: impl FnOnce() -> Element) -> CollectedRender {
        collect_islands(|| render_element(element()))
    }

    fn outcome(element: impl FnOnce() -> Element) -> String {
        let render = render(element);
        match render.error {
            Some(error) => format!("failed: {error}"),
            None => render.html,
        }
    }

    type Pages = Vec<(&'static str, String)>;

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn a_boundary_shows_its_fallback_in_the_page() -> Result<(), String> {
        struct Report {
            pages: Pages,
        }

        fn produce() -> Report {
            let siblings = rsx! {
                Guard { p { "a" } Failing {} }
                Guard { p { "b" } }
                Guard { Failing { error: "z" } }
            };
            let nested = rsx! {
                Guard { p { "a" } Guard { Failing {} } }
            };
            let both = rsx! {
                Guard { Failing {} Guard { Failing { error: "z" } } }
            };
            let slot = Slot::from_element(rsx! { Guard { Failing {} } });
            Report {
                pages: vec![
                    ("<i>x</i><p>b</p><i>z</i>", outcome(|| siblings)),
                    ("<p>a</p><i>x</i>", outcome(|| nested)),
                    ("<i>x</i>", outcome(|| both)),
                    (
                        "<div style=\"display:contents\" data-frosh-slot-target=\"0\"><i>x</i></div>",
                        outcome(|| rsx! { SlotView { slot } }),
                    ),
                ],
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            match pages.iter().find(|(expected, html)| html != expected) {
                Some((expected, html)) => Err(format!("expected {expected}\n     got {html}")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.failed-components+1/test]
    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn an_element_with_an_error_counts_as_failed() -> Result<(), String> {
        struct Report {
            pages: Pages,
        }

        fn helper() -> Element {
            Err(std::io::Error::other("x"))?
        }

        fn produce() -> Report {
            let guarded = rsx! {
                Guard { p { "a" } {helper()} }
            };
            let listed = rsx! {
                Guard { {["a", "b"].map(|_| helper()).into_iter()} }
            };
            let fallback = rsx! {
                Guard { ErrorBoundary { handle_error: |_| rsx! { {helper()} }, Failing { error: "y" } } }
            };
            Report {
                pages: vec![
                    ("<i>x</i>", outcome(|| guarded)),
                    ("<i>x</i>", outcome(|| listed)),
                    ("<i>x</i>", outcome(|| fallback)),
                    ("failed: x", outcome(|| rsx! { p { "a" } {helper()} })),
                ],
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            match pages.iter().find(|(expected, html)| html != expected) {
                Some((expected, html)) => Err(format!("expected {expected}\n     got {html}")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn a_failing_fallback_goes_to_the_outer_boundary() -> Result<(), String> {
        struct Report {
            pages: Pages,
        }

        fn produce() -> Report {
            let outer = rsx! {
                Guard { FailingFallback { Failing {} } }
                p { "a" }
            };
            let chain = rsx! {
                Guard { PassesOn { FailingFallback { Failing {} } } }
            };
            Report {
                pages: vec![
                    ("<i>y</i><p>a</p>", outcome(|| outer)),
                    ("<i>y</i>", outcome(|| chain)),
                    (
                        "failed: y",
                        outcome(|| rsx! { FailingFallback { Failing {} } }),
                    ),
                    ("failed: x", outcome(|| rsx! { PassesOn { Failing {} } })),
                    ("failed: x", outcome(|| rsx! { Endless {} })),
                ],
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            match pages.iter().find(|(expected, html)| html != expected) {
                Some((expected, html)) => Err(format!("expected {expected}\n     got {html}")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn a_boundary_takes_errors_of_islands_and_slots() -> Result<(), String> {
        struct Report {
            pages: Pages,
        }

        fn produce() -> Report {
            let slot = || Slot::from_element(rsx! { Failing {} });
            let shown = slot();
            let island = rsx! { Guard { Label {} } };
            let js_children = rsx! { Guard { JsIsland { module: "Chart", Failing {} } } };
            Report {
                pages: vec![
                    ("<i>no text</i>", outcome(|| island)),
                    ("<i>x</i>", outcome(|| js_children)),
                    (
                        "<i>x</i>",
                        outcome(|| rsx! { Guard { Label { text: "a", slot: slot() } } }),
                    ),
                    (
                        "<i>x</i>",
                        outcome(|| {
                            let props = json!({ "slots": [slot()] });
                            rsx! { Guard { JsIsland { module: "Chart", props } } }
                        }),
                    ),
                    (
                        "<i>x</i><i>x</i>",
                        outcome(|| {
                            rsx! {
                                Guard { SlotView { slot: shown.clone() } }
                                Guard { SlotView { slot: shown } }
                            }
                        }),
                    ),
                    ("failed: x", outcome(|| rsx! { SlotView { slot: slot() } })),
                    (
                        "failed: x",
                        outcome(|| {
                            let id = slot().id();
                            rsx! { p { "{id}" } }
                        }),
                    ),
                ],
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            match pages.iter().find(|(expected, html)| html != expected) {
                Some((expected, html)) => Err(format!("expected {expected}\n     got {html}")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn islands_and_slots_pass_on_their_errors() -> Result<(), String> {
        struct Report {
            pages: Pages,
        }

        fn chart(props: serde_json::Value, children: Element) -> Element {
            JsIsland(JsIslandProps {
                module: "Chart".to_owned(),
                export: None,
                props,
                wrapper: None,
                island_key: None,
                ssr_html: None,
                children,
            })
        }

        fn produce() -> Report {
            let slot = || Slot::from_element(rsx! { Failing {} });
            let label = |text: &str, slot| {
                Label(LabelProps {
                    text: text.to_owned(),
                    slot,
                })
            };
            Report {
                pages: vec![
                    ("failed: no text", outcome(|| label("", None))),
                    ("failed: x", outcome(|| label("a", Some(slot())))),
                    (
                        "failed: x",
                        outcome(|| chart(json!({}), rsx! { Failing {} })),
                    ),
                    (
                        "failed: x",
                        outcome(|| chart(json!({ "slots": [slot()] }), rsx! {})),
                    ),
                    (
                        "failed: x",
                        outcome(|| {
                            let panels = json!([{ "title": "a" }, { "body": slot() }]);
                            chart(json!({ "tabs": { "panels": panels } }), rsx! {})
                        }),
                    ),
                    (
                        "failed: x",
                        outcome(|| SlotView(SlotViewProps { slot: slot() })),
                    ),
                ],
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            match pages.iter().find(|(expected, html)| html != expected) {
                Some((expected, html)) => Err(format!("expected {expected}\n     got {html}")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn nothing_of_what_failed_reaches_the_browser() -> Result<(), String> {
        struct Report {
            state: String,
            slots: Vec<usize>,
            head: Vec<String>,
            html: String,
        }

        #[component]
        fn Page() -> Element {
            let titled = || Slot::from_element(rsx! { Head { title { "Slot" } } });
            rsx! {
                Label { text: "before" }
                ErrorBoundary {
                    handle_error: |_| rsx! {
                        Head { title { "Fallback" } }
                        Label { text: "fallback" }
                    },
                    Head { title { "Gone" } }
                    Label { text: "gone", slot: titled() }
                    Failing {}
                }
                Label { text: "after", slot: Slot::from_element(rsx! { "kept" }) }
            }
        }

        fn produce() -> Report {
            let render = render(|| rsx! { Page {} });
            Report {
                state: inject_state_script(String::new(), &render.state),
                slots: render.slots.iter().map(|slot| slot.id).collect(),
                head: render.head.into_iter().map(|element| element.raw).collect(),
                html: render.html,
            }
        }

        fn assert_report(
            Report {
                state,
                slots,
                head,
                html,
            }: Report,
        ) -> Result<(), String> {
            let island = |id: usize, text: &str, slot: &str| {
                let size = format!("{{\"$frosh_signal\":\"size of {text}\"}}");
                let props = format!("{{\"size\":{size},\"slot\":{slot}}}");
                format!("{{\"id\":{id},\"name\":\"Label\",\"props\":{props}}}")
            };
            let islands = [
                island(0, "before", "null"),
                island(1, "fallback", "null"),
                island(2, "after", "{\"$frosh_slot\":0}"),
            ]
            .join(",");
            let signals = "\"size of after\":5,\"size of before\":6,\"size of fallback\":8";
            let json = format!("{{\"islands\":[{islands}],\"signals\":{{{signals}}}}}");
            if !state.contains(&format!(">{json}</script>")) || slots != [0] {
                return Err(format!("expected {json}, got {state}, slots {slots:?}"));
            }
            if head != ["<title>Fallback</title>"] {
                return Err(format!("the head holds {head:?}"));
            }
            let texts = ["before", "fallback", "after"];
            let shown = texts.map(|text| html.contains(&format!("><b>{text}</b></frosh-island>")));
            if shown != [true; 3] || html.contains("gone") {
                return Err(format!("the page shows {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
