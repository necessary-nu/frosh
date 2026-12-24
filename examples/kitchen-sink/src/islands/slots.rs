use frosh::prelude::*;

#[island]
pub fn Disclosure(start_open: bool, body: Slot) -> Element {
    let mut open = use_signal(|| start_open);
    rsx! {
        div { class: "disclosure",
            button { onclick: move |_| open.toggle(),
                if open() { "Hide" } else { "Show" }
            }
            if open() {
                SlotView { slot: body }
            }
        }
    }
}

/// Shows HTML from a user, which the browser puts on the page.
#[island]
pub fn Note(html: String) -> Element {
    let mut is_shown = use_signal(|| false);
    rsx! {
        button { class: "note", onclick: move |_| is_shown.toggle(), "Note" }
        if is_shown() {
            div { dangerous_inner_html: html }
        }
    }
}

#[island]
pub fn Tabs(first: Slot, second: Slot, #[props(default)] footer: Slot) -> Element {
    let mut on_second = use_signal(|| false);
    rsx! {
        div { class: "tabs",
            button { onclick: move |_| on_second.toggle(), "Switch" }
            SlotView { slot: if on_second() { second } else { first } }
            footer { SlotView { slot: footer } }
        }
    }
}

#[island]
pub fn SelectableCard(body: Slot) -> Element {
    let mut clicks = use_signal(|| 0);
    let mut removals = use_signal(|| 0);
    rsx! {
        div { onclick: move |_| clicks += 1,
            button { onkeydown: move |_| removals += 1, "Remove" }
            output { "clicks={clicks} removals={removals}" }
            SlotView { slot: body }
        }
    }
}

#[island]
pub fn SearchBox(label: String) -> Element {
    let mut keys = use_signal(|| 0);
    rsx! {
        div {
            input { aria_label: "{label}", onkeydown: move |_| keys += 1 }
            output { "keys={keys}" }
            button {
                onclick: move |event| {
                    event.stop_propagation();
                    keys.set(0);
                },
                "Clear"
            }
        }
    }
}

#[island]
pub fn ThemeToggle() -> Element {
    let mut dark = use_signal(|| false);
    rsx! {
        button { onclick: move |_| dark.toggle(),
            if dark() { "Dark" } else { "Light" }
        }
    }
}

#[cfg(test)]
#[cfg(server)]
mod tests {
    use super::*;

    #[test]
    fn slot_islands_render_their_first_state() -> Result<(), String> {
        struct Report {
            disclosure: String,
            tabs: String,
            card: String,
            toggle: String,
        }

        fn text(content: &str) -> Slot {
            Slot::from_element(rsx! { p { "{content}" } })
        }

        fn produce() -> Report {
            let nested = Slot::from_element(SearchBox(SearchBoxProps {
                label: "Find".to_owned(),
                frosh_key: None,
            }));
            Report {
                disclosure: frosh::render_element(Disclosure(DisclosureProps {
                    start_open: false,
                    body: text("closed"),
                    frosh_key: None,
                })),
                tabs: frosh::render_element(Tabs(TabsProps {
                    first: text("first"),
                    second: text("second"),
                    footer: Slot::default(),
                    frosh_key: None,
                })),
                card: frosh::render_element(SelectableCard(SelectableCardProps {
                    body: nested,
                    frosh_key: None,
                })),
                toggle: frosh::render_element(ThemeToggle(ThemeToggleProps { frosh_key: None })),
            }
        }

        fn assert_report(
            Report {
                disclosure,
                tabs,
                card,
                toggle,
            }: Report,
        ) -> Result<(), String> {
            if disclosure.contains("closed") {
                return Err(format!("a closed slot is on the page: {disclosure}"));
            }
            if !tabs.contains("<p>first</p>") || tabs.contains("<p>second</p>") {
                return Err(format!("the first tab should show: {tabs}"));
            }
            if !toggle.contains("<button>Light</button>") {
                return Err(format!("the propless island did not render: {toggle}"));
            }
            if !card.contains("Find") {
                return Err(format!("the card lost its slot: {card}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
