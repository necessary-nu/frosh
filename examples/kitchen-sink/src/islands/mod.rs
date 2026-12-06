use frosh::prelude::*;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "counter",
            button { onclick: move |_| count += 1, "Count: {count}" }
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
