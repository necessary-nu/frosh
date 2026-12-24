use std::cell::RefCell;
use std::rc::Rc;

use frosh::prelude::*;

#[island]
pub fn Gauge(level: f64) -> Element {
    let mut presses = use_signal(|| 0);
    rsx! {
        button { onclick: move |_| presses += 1, "level={level} presses={presses}" }
    }
}

/// Breaks hydration: the browser renders another element than the server.
#[island]
pub fn BrowserOnly(shared: IslandSignal<i32>) -> Element {
    let value = shared.bind_signal();
    rsx! {
        if IS_BROWSER {
            p { "browser {value}" }
        } else {
            b { "server {value}" }
        }
    }
}

/// Breaks a rule in the browser: only a slot can bring a JS island into a Rust
/// one. On the server that would fail the whole page.
#[island]
pub fn HostsWidget() -> Element {
    rsx! {
        b { "host" }
        if IS_BROWSER {
            JsIsland { module: "/lab/widget.js" }
        }
    }
}

#[component]
pub fn StockCount(is_open: bool) -> Element {
    if !is_open {
        Err(std::io::Error::other("the warehouse is closed"))?;
    }
    rsx! { b { "3" } }
}

/// Holds a part that fails on the server and in the browser, until it is tried
/// again.
#[island]
pub fn Stock(item: String) -> Element {
    let mut is_open = use_signal(|| false);
    rsx! {
        "{item}: "
        ErrorBoundary {
            handle_error: move |errors: ErrorContext| {
                let retry = move |_| {
                    is_open.set(true);
                    errors.clear_errors();
                };
                rsx! {
                    "unknown "
                    button { onclick: retry, "Ask again" }
                }
            },
            StockCount { is_open: is_open() }
        }
        " today"
    }
}

/// Has a part of its head that fails on the server and in the browser, until it
/// is tried again.
#[island]
pub fn StockTitle(item: String, nonce: String) -> Element {
    let mut is_open = use_signal(|| false);
    let boundary = use_hook(|| Rc::new(RefCell::new(None::<ErrorContext>)));
    let shown = Rc::clone(&boundary);
    let unknown = format!("{item}: unknown");
    rsx! {
        Head {
            meta { name: "stock-of", content: "{item}" }
            ErrorBoundary {
                handle_error: move |errors: ErrorContext| {
                    shown.replace(Some(errors));
                    rsx! {
                        title { "{unknown}" }
                        meta { name: "robots", content: "noindex" }
                        script { nonce: nonce.clone(), "(window.ran ??= []).push('unknown');" }
                    }
                },
                StockCount { is_open: is_open() }
                title { "{item}: 3" }
            }
        }
        button {
            onclick: move |_| {
                is_open.set(true);
                if let Some(errors) = boundary.take() {
                    errors.clear_errors();
                }
            },
            "Ask about {item}"
        }
    }
}

#[component]
fn Panics() -> Element {
    panic!("out of order")
}

/// Breaks hydration: the browser cannot take the panic to the boundary.
#[island]
pub fn Unsound(#[props(default)] help: Slot) -> Element {
    rsx! {
        "Machine: "
        ErrorBoundary {
            handle_error: move |_| rsx! {
                i { "out of order" }
                SlotView { slot: help.clone() }
            },
            Panics {}
        }
        "."
    }
}

#[component]
fn Lever(onpull: EventHandler<MouseEvent>) -> Element {
    rsx! { button { class: "child", onclick: move |event| onpull.call(event), "Pull" } }
}

/// Works until its buttons break it: in a render, in a task, in an effect, or in
/// an event handler, its own or one it gave to a child.
#[island]
pub fn Fuse(place: String, load: IslandSignal<i32>, #[props(default)] help: Slot) -> Element {
    let mut load = load.bind_signal();
    let mut is_blown = use_signal(|| false);
    let mut presses = use_signal(|| 0);
    let in_handler = move |_| {
        if IS_BROWSER {
            panic!("short circuit");
        }
    };
    let in_child = move |_| {
        assert!(!IS_BROWSER || presses() > 0, "jammed");
        load += 1;
    };
    let while_writing = move |_| {
        presses += 1;
        let mut load = load.write();
        *load = 99;
        if IS_BROWSER {
            panic!("stuck");
        }
    };
    let while_reading = move |_| {
        let load = load.read();
        if IS_BROWSER {
            panic!("stuck at {load}");
        }
    };
    let while_writing_own = move |_| {
        let mut presses = presses.write();
        *presses = 99;
        if IS_BROWSER {
            panic!("stuck for good");
        }
    };
    let in_task = move |_| {
        spawn(async { panic!("melted") });
    };
    let mut is_worn = use_signal(|| false);
    use_effect(move || assert!(!is_worn(), "worn out"));
    rsx! {
        Head { meta { name: "fuse-{place}", content: "{presses}" } }
        button { class: "press", onclick: move |_| presses += 1, "{presses} presses" }
        button { class: "load", onclick: move |_| load += 1, "load {load}" }
        button { class: "render", onclick: move |_| is_blown.set(true), "Overload" }
        button { class: "handler", onclick: in_handler, "Short" }
        Lever { onpull: in_child }
        button { class: "writing", onclick: while_writing, "Turn up" }
        button { class: "reading", onclick: while_reading, "Measure" }
        button { class: "own", onclick: while_writing_own, "Force" }
        button { class: "task", onclick: in_task, "Melt" }
        button { class: "effect", onclick: move |_| is_worn.set(true), "Wear out" }
        if is_blown() {
            Panics {}
        }
        SlotView { slot: help }
    }
}

#[component]
fn Resizes() -> Element {
    let mut resizes = use_signal(|| 0);
    use_window_event("resize", move |_| resizes += 1);
    rsx! { i { "{resizes} resizes" } }
}

/// Hears what happens anywhere on the page. Escape breaks it for a moment.
#[island]
pub fn Shortcuts(load: IslandSignal<i32>) -> Element {
    let mut load = load.bind_signal();
    let mut keys = use_signal(String::new);
    let mut is_measuring = use_signal(|| true);
    use_window_event("keydown", move |event| {
        let key = event.data::<KeyboardData>().key();
        if key == Key::Named(NamedKey::Escape) {
            let _load = load.write();
            panic!("no way out");
        }
        if key == Key::Named(NamedKey::F1) {
            event.prevent_default();
        }
        keys.write().push_str(&key.to_string());
    });
    use_document_event("visibilitychange", move |_| is_measuring.toggle());
    rsx! {
        b { "keys: {keys}, load {load}" }
        if is_measuring() {
            Resizes {}
        }
    }
}

#[cfg(test)]
#[cfg(server)]
mod tests {
    use super::*;

    #[test]
    fn island_boundaries_show_fallbacks_on_the_server() -> Result<(), String> {
        struct Report {
            html: String,
            error: Option<String>,
            children_work: [bool; 2],
        }

        fn produce() -> Report {
            let render = frosh::island::collect_islands(|| {
                let stock = Stock(StockProps {
                    item: "Shoes".to_owned(),
                    frosh_key: None,
                });
                let machine = Unsound(UnsoundProps {
                    help: Slot::default(),
                    frosh_key: None,
                });
                frosh::render_element(rsx! { {stock} {machine} })
            });
            Report {
                html: render.html,
                error: render.error.map(|error| error.to_string()),
                children_work: [
                    StockCount(StockCountProps { is_open: false }).is_ok(),
                    std::panic::catch_unwind(Panics).is_ok(),
                ],
            }
        }

        fn assert_report(
            Report {
                html,
                error,
                children_work,
            }: Report,
        ) -> Result<(), String> {
            if children_work.contains(&true) {
                return Err(format!("nothing for a boundary to take: {children_work:?}"));
            }
            if let Some(error) = error {
                return Err(format!("no boundary took this: {error}"));
            }
            let stock = "unknown <button>Ask again</button>";
            for part in [
                format!("Shoes: {stock} today"),
                "Machine: <i>out of order</i><div ".to_owned(),
                "</div>.".to_owned(),
            ] {
                if !html.contains(&part) {
                    return Err(format!("{part} is missing: {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[test]
    fn a_head_holds_the_fallback_of_its_boundary() -> Result<(), String> {
        struct Report {
            head: Vec<String>,
            html: String,
        }

        fn produce() -> Report {
            let render = frosh::island::collect_islands(|| {
                frosh::render_element(StockTitle(StockTitleProps {
                    item: "Shoes".to_owned(),
                    nonce: "n1".to_owned(),
                    frosh_key: None,
                }))
            });
            Report {
                head: render.head.into_iter().map(|element| element.raw).collect(),
                html: render.html,
            }
        }

        fn assert_report(Report { head, html }: Report) -> Result<(), String> {
            let is_right = |raw: &String| !raw.contains("Shoes: 3");
            if !head[1].contains("Shoes: unknown") || head.len() != 4 || !head.iter().all(is_right)
            {
                return Err(format!("the head holds {head:?}"));
            }
            if !html.contains("<template data-frosh-client-head=\"true\"><meta name=\"stock-of\"") {
                return Err(format!("the island has no head of its own: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn failing_islands_still_render_on_the_server() -> Result<(), String> {
        struct Report {
            html: String,
            error: Option<String>,
        }

        fn produce() -> Report {
            #[component]
            fn LeverAlone() -> Element {
                Lever(LeverProps {
                    onpull: EventHandler::default(),
                })
            }

            let render = frosh::island::collect_islands(|| {
                let host = HostsWidget(HostsWidgetProps { frosh_key: None });
                let fuse = Fuse(FuseProps {
                    place: "test".to_owned(),
                    load: IslandSignal::named("fuse_test", 2),
                    help: Slot::default(),
                    frosh_key: None,
                });
                frosh::render_element(rsx! {
                    Gauge { level: f64::INFINITY }
                    BrowserOnly { shared: IslandSignal::named("failures_test", 4) }
                    {host}
                    {fuse}
                    Shortcuts { load: IslandSignal::named("fuse_test", 2) }
                    LeverAlone {}
                })
            });
            Report {
                html: render.html,
                error: render.error.map(|error| error.to_string()),
            }
        }

        fn assert_report(Report { html, error }: Report) -> Result<(), String> {
            if let Some(error) = error {
                return Err(format!("an island fails on the server already: {error}"));
            }
            for part in [
                "level=inf presses=0",
                "<b>server 4</b>",
                "<b>host</b>",
                "load 2</button>",
                "<b>keys: , load 2</b><i>0 resizes</i>",
                "<button class=\"child\">Pull</button><button class=\"writing\">",
            ] {
                if !html.contains(part) {
                    return Err(format!("{part} is missing: {html}"));
                }
            }
            if !html.ends_with("<button class=\"child\">Pull</button>") {
                return Err(format!("the lever alone is no button: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
