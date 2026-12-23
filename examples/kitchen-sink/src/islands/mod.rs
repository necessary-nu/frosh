use frosh::prelude::*;

pub mod failures;
pub mod head;
pub mod slots;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "counter",
            button { onclick: move |_| count += 1, "Count: {count}" }
        }
    }
}

#[island]
pub fn RecordId(id: u64) -> Element {
    let mut shown = use_signal(|| false);
    rsx! {
        button { onclick: move |_| shown.set(true),
            if shown() { "Record {id}" } else { "Show id" }
        }
    }
}

#[island(wrapper = "tbody")]
pub fn TableRows(label: String) -> Element {
    rsx! {
        tr { td { "{label}" } }
    }
}

#[island]
pub fn OuterCard(title: String, start: i32) -> Element {
    rsx! {
        section { class: "outer-card",
            h3 { "{title}" }
            Counter { initial: start }
        }
    }
}

#[island]
pub fn SlotShell(heading: String, body: Slot) -> Element {
    rsx! {
        article { class: "slot-shell",
            h3 { "{heading}" }
            SlotView { slot: body }
        }
    }
}

#[island]
pub fn SignalDisplay(shared: IslandSignal<i32>, tags: IslandSignal<Vec<String>>) -> Element {
    let val = shared.bind_signal();
    let show = IslandSignal::named("ks_visible", val() > 0);
    rsx! {
        div { class: "signal-display",
            span { "Shared: {val}" }
            If { when: show,
                strong { "positive" }
            }
            ul {
                Each {
                    items: tags,
                    render: |tag: String| rsx! { li { "{tag}" } },
                }
            }
        }
    }
}

#[island]
pub fn SignalTrigger(shared: IslandSignal<i32>) -> Element {
    let mut val = shared.bind_signal();
    rsx! {
        button { onclick: move |_| val += 1, "Bump ({val})" }
    }
}

#[cfg(all(test, server))]
mod tests {
    use frosh::prelude::*;

    use super::{RecordId, RecordIdProps};

    #[test]
    fn record_id_serializes_beyond_double_precision() -> Result<(), String> {
        struct Report {
            html: String,
            props: String,
        }

        fn produce() -> Report {
            let props = RecordIdProps {
                id: (1 << 53) + 1,
                frosh_key: None,
            };
            let page = frosh::island::collect_islands(|| render_element(RecordId(props)));
            Report {
                html: page.html,
                props: page.state.islands[0].props.to_string(),
            }
        }

        fn assert_report(Report { html, props }: Report) -> Result<(), String> {
            if props != r#"{"id":9007199254740993}"# {
                return Err(format!("the id lost its precision: {props}"));
            }
            if !html.contains("Show id") {
                return Err(format!("the id shows before its button is pressed: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
