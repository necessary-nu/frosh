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

#[cfg(test)]
#[cfg(server)]
mod tests {
    use super::*;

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
