//! Islands that stay on the page while a client navigation gives them new props.

use frosh::prelude::*;
use serde::{Deserialize, Serialize};

#[island]
pub fn CartPanel(
    currency: String,
    start: i32,
    is_open: bool,
    total: IslandSignal<i32>,
    body: Slot,
) -> Element {
    let mut items = use_signal(|| start);
    let mut open = use_signal(|| is_open);
    let mut total = total.bind_signal();
    rsx! {
        input { aria_label: "Note" }
        button { class: "add", onclick: move |_| items += 1, "{items} items" }
        button { class: "pay", onclick: move |_| total += 1, "{total} {currency}" }
        button { class: "toggle", onclick: move |_| open.toggle(), "Details" }
        if open() {
            SlotView { slot: body }
        }
    }
}

/// Decodes only up to 100, although the server can send more.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Percent(pub u8);

impl From<Percent> for u8 {
    fn from(Percent(value): Percent) -> Self {
        value
    }
}

impl TryFrom<u8> for Percent {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value > 100 {
            return Err(format!("{value} is no percentage"));
        }
        Ok(Self(value))
    }
}

#[island]
pub fn Progress(done: Percent) -> Element {
    let mut presses = use_signal(|| 0);
    let Percent(done) = done;
    rsx! {
        button { onclick: move |_| presses += 1, "{done}% {presses}" }
    }
}

/// Breaks when a kept one renders again in the browser with a high level.
#[island]
pub fn Fragile(level: i32) -> Element {
    if IS_BROWSER && level > 2 {
        panic!("level {level} is too high");
    }
    let mut events = use_signal(|| 0);
    rsx! {
        b { "level {level}" }
        button {
            onclick: move |event| {
                event.prevent_default();
                events += 1;
            },
            onfocus: move |_| events += 1,
            "{events} events"
        }
    }
}

#[cfg(test)]
#[cfg(server)]
mod tests {
    use super::*;

    #[test]
    fn kept_islands_render_their_props_on_the_server() -> Result<(), String> {
        struct Report {
            cart: String,
            progress: String,
            fragile: String,
            decoded: [bool; 2],
        }

        fn produce() -> Report {
            let cart = CartPanelProps {
                currency: "NOK".to_owned(),
                start: 3,
                is_open: true,
                total: IslandSignal::new(7),
                body: Slot::from_element(rsx! { "body" }),
                frosh_key: None,
            };
            let progress = ProgressProps {
                done: Percent(101),
                frosh_key: None,
            };
            let fragile = FragileProps {
                level: 3,
                frosh_key: None,
            };
            Report {
                cart: frosh::render_element(CartPanel(cart)),
                progress: frosh::render_element(Progress(progress)),
                fragile: frosh::render_element(Fragile(fragile)),
                decoded: [100, 101].map(|value| {
                    let sent = frosh::serde_json::to_value(Percent(value)).unwrap();
                    frosh::serde_json::from_value::<Percent>(sent).is_ok()
                }),
            }
        }

        fn assert_report(
            Report {
                cart,
                progress,
                fragile,
                decoded,
            }: Report,
        ) -> Result<(), String> {
            for expected in ["3 items", "7 NOK", "body"] {
                if !cart.contains(expected) {
                    return Err(format!("the cart lacks {expected}: {cart}"));
                }
            }
            if !progress.contains("101% 0") || !fragile.contains("level 3") {
                return Err(format!("unexpected server HTML: {progress} {fragile}"));
            }
            if decoded != [true, false] {
                return Err(format!("only 100 is a percentage: {decoded:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
