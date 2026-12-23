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

/// Breaks a rule: only a slot can bring a JS island into a Rust one.
#[island]
pub fn HostsWidget() -> Element {
    rsx! {
        b { "host" }
        JsIsland { module: "/lab/widget.js" }
    }
}

#[cfg(test)]
#[cfg(server)]
mod tests {
    use super::*;

    #[test]
    fn failing_islands_still_render_on_the_server() -> Result<(), String> {
        struct Report {
            gauge: String,
            browser_only: String,
            hosts_widget: String,
        }

        fn produce() -> Report {
            Report {
                gauge: frosh::render_element(Gauge(GaugeProps {
                    level: f64::INFINITY,
                    frosh_key: None,
                })),
                browser_only: frosh::render_element(BrowserOnly(BrowserOnlyProps {
                    shared: IslandSignal::named("failures_test", 4),
                    frosh_key: None,
                })),
                hosts_widget: frosh::render_element(HostsWidget(HostsWidgetProps {
                    frosh_key: None,
                })),
            }
        }

        fn assert_report(
            Report {
                gauge,
                browser_only,
                hosts_widget,
            }: Report,
        ) -> Result<(), String> {
            if !hosts_widget.contains("<b>host</b>") {
                return Err(format!("the host should render without it: {hosts_widget}"));
            }
            if !gauge.contains("level=inf presses=0") || !browser_only.contains("<b>server 4</b>") {
                return Err(format!("unexpected server HTML: {gauge} {browser_only}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
