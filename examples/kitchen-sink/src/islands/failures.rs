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

#[component]
fn Panics() -> Element {
    panic!("out of order")
}

/// Breaks hydration: the browser cannot take the panic to the boundary.
#[island]
pub fn Unsound() -> Element {
    rsx! {
        "Machine: "
        ErrorBoundary { handle_error: |_| rsx! { i { "out of order" } }, Panics {} }
        "."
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
                let machine = Unsound(UnsoundProps { frosh_key: None });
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
            let marked = |text: &str| format!("<!--frosh-fallback-->{text}<!--/frosh-fallback-->");
            let stock = marked("unknown <button>Ask again</button>");
            let machine = marked("<i>out of order</i>");
            for part in [
                format!("Shoes: {stock} today"),
                format!("Machine: {machine}."),
            ] {
                if !html.contains(&part) {
                    return Err(format!("{part} is missing: {html}"));
                }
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
            let render = frosh::island::collect_islands(|| {
                let host = HostsWidget(HostsWidgetProps { frosh_key: None });
                frosh::render_element(rsx! {
                    Gauge { level: f64::INFINITY }
                    BrowserOnly { shared: IslandSignal::named("failures_test", 4) }
                    {host}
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
            for part in ["level=inf presses=0", "<b>server 4</b>", "<b>host</b>"] {
                if !html.contains(part) {
                    return Err(format!("{part} is missing: {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
