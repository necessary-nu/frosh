//! Shows the fallback of an `ErrorBoundary` in a page that is rendered once.
//!
//! In the browser a boundary renders again when it takes an error. On the server
//! that would also start the tasks of other components, and those of an island
//! may only work in a browser. So the tree is rendered anew, and a boundary that
//! took an error has it from the start.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::panic::Location;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::dioxus_vdom::{
    CapturedError, ReactiveContext, current_scope_id, has_context, provide_create_error_boundary,
};
use dioxus::prelude::*;

use crate::island::sign_marker;

/// Bounds a fallback that holds another boundary with the same fallback.
const MAX_ATTEMPTS: usize = 16;

/// Finds a boundary again in the next attempt: its number in the boundary around
/// it, after the path of that one. The outermost is the one Dioxus adds.
type Path = Vec<usize>;

struct Boundary {
    path: Path,
    outer: Option<usize>,
    inner_count: usize,
    errors: ErrorContext,
    /// Of a boundary that shows its fallback: whether something wrote to
    /// `errors` since.
    is_written: Option<Arc<AtomicBool>>,
}

impl Boundary {
    /// What failed in the children, or in the fallback if that is shown.
    fn new_error(&self) -> Option<CapturedError> {
        let is_written = self.is_written.as_ref();
        let is_new = is_written.is_none_or(|written| written.load(Ordering::Relaxed));
        self.errors.error().filter(|_| is_new)
    }
}

/// Tells a fallback that passes on the error it was given from one that did not
/// fail. The errors themselves are equal.
fn watch_writes(errors: &ErrorContext) -> Arc<AtomicBool> {
    let is_written = Arc::new(AtomicBool::new(false));
    let written = Arc::clone(&is_written);
    let watch = ReactiveContext::new_with_callback(
        move || written.store(true, Ordering::Relaxed),
        current_scope_id(),
        Location::caller(),
    );
    watch.run_in(|| errors.error());
    is_written
}

#[derive(Default)]
struct Attempt {
    taken: BTreeMap<Path, CapturedError>,
    boundaries: Vec<Boundary>,
}

#[derive(Clone, Copy)]
struct BoundaryIndex(usize);

#[derive(Clone, Copy)]
struct ShowsFallback;

/// Runs in the scope of the boundary.
fn create_boundary() -> ErrorContext {
    let attempt = consume_context::<Rc<RefCell<Attempt>>>();
    let outer = try_consume_context().map(|BoundaryIndex(outer)| outer);
    let mut attempt = attempt.borrow_mut();
    let path = outer.map_or_else(Path::new, |outer| {
        let outer = &mut attempt.boundaries[outer];
        let mut path = outer.path.clone();
        path.push(outer.inner_count);
        outer.inner_count += 1;
        path
    });
    let taken = attempt.taken.get(&path).cloned();
    let shows_fallback = taken.is_some();
    let errors = ErrorContext::new(taken);
    if shows_fallback {
        provide_context(ShowsFallback);
    }
    provide_context(BoundaryIndex(attempt.boundaries.len()));
    attempt.boundaries.push(Boundary {
        path,
        outer,
        inner_count: 0,
        errors: errors.clone(),
        is_written: shows_fallback.then(|| watch_writes(&errors)),
    });
    errors
}

#[derive(Default)]
pub(crate) struct TakenErrors {
    by_path: BTreeMap<Path, CapturedError>,
    /// Also those of boundaries that are gone since.
    pub(crate) all: Vec<CapturedError>,
    attempts: usize,
}

pub(crate) enum Outcome {
    /// Every boundary shows its children or its fallback.
    Whole,
    /// A boundary took an error, so it has to be rendered from the start.
    Again,
    /// No boundary took the error.
    Failed(CapturedError),
}

impl TakenErrors {
    // [spec:frosh:req:ssr.error-boundaries+1]
    pub(crate) fn rebuild(&mut self, vdom: &mut VirtualDom) -> Outcome {
        let attempt = Rc::new(RefCell::new(Attempt {
            taken: std::mem::take(&mut self.by_path),
            boundaries: Vec::new(),
        }));
        vdom.in_scope(ScopeId::ROOT, || {
            provide_context(Rc::clone(&attempt));
            provide_create_error_boundary(create_boundary);
        });
        vdom.rebuild_in_place();
        let Attempt { taken, boundaries } = attempt.take();
        self.by_path = taken;
        self.attempts += 1;
        self.learn_from(&boundaries)
    }

    fn learn_from(&mut self, boundaries: &[Boundary]) -> Outcome {
        let mut failed = BTreeMap::new();
        for boundary in boundaries {
            let Some(error) = boundary.new_error() else {
                continue;
            };
            // A boundary does not take the errors of its own fallback.
            let mut taker = boundary;
            while let (Some(_), Some(outer)) = (&taker.is_written, taker.outer) {
                taker = &boundaries[outer];
            }
            failed.entry(taker.path.clone()).or_insert(error);
        }
        if let Some(error) = failed.remove([].as_slice()) {
            return Outcome::Failed(error);
        }
        let Some((_, last)) = failed.last_key_value() else {
            return Outcome::Whole;
        };
        if self.attempts == MAX_ATTEMPTS {
            return Outcome::Failed(last.clone());
        }

        let mut taker: Option<Path> = None;
        for (path, error) in failed {
            // What stood inside a boundary that shows its fallback is gone.
            if taker.as_ref().is_some_and(|taker| path.starts_with(taker)) {
                continue;
            }
            self.all.push(error.clone());
            self.by_path.retain(|known, _| !known.starts_with(&path));
            self.by_path.insert(path.clone(), error);
            taker = Some(path);
        }
        Outcome::Again
    }
}

/// Renders an island with a mark at each end of its fallbacks. In the browser
/// the island hydrates without them, since a boundary there shows its fallback
/// only when it renders again.
// [spec:frosh:req:ssr.error-boundaries+1]
pub(crate) fn render_with_marks(vdom: &VirtualDom) -> String {
    let mut renderer = dioxus_ssr::Renderer::new();
    renderer.set_render_components(|renderer, out, vdom, scope| {
        let is_fallback = vdom.in_scope(scope, has_context::<ShowsFallback>).is_some();
        let mark = |out: &mut dyn std::fmt::Write, name| {
            let signed = sign_marker(name);
            write!(out, "<template data-frosh-marker=\"{signed}\"></template>")
        };
        if is_fallback {
            mark(out, "fallback")?;
        }
        renderer.render_scope(out, vdom, scope)?;
        if is_fallback {
            mark(out, "/fallback")?;
        }
        Ok(())
    });
    renderer.render(vdom)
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
    fn GuardedIsland() -> Element {
        render_island_boundary("Guarded", None, None, json!({}), (), |_: ()| {
            rsx! { "a" Guard { Failing {} } "b" }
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

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn fallbacks_have_marks_only_inside_islands() -> Result<(), String> {
        struct Report {
            island: String,
            forged: String,
        }

        fn produce() -> Report {
            let forged = "<!--frosh-fallback-->a<!--/frosh-fallback-->";
            Report {
                island: outcome(|| rsx! { GuardedIsland {} }),
                forged: outcome(|| rsx! { p { dangerous_inner_html: forged } }),
            }
        }

        fn assert_report(Report { island, forged }: Report) -> Result<(), String> {
            let content = "a<!--frosh-fallback--><i>x</i><!--/frosh-fallback-->b";
            if !island.contains(&format!(">{content}</frosh-island>")) {
                return Err(format!("the island shows {island}"));
            }
            if forged != "<p><!-- frosh-fallback-->a<!-- /frosh-fallback--></p>" {
                return Err(format!("raw HTML can hold the marks: {forged}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
