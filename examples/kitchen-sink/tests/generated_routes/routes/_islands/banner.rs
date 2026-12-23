use frosh::prelude::*;

#[island]
pub fn Banner(text: String) -> Element {
    rsx! { header { "{text}" } }
}
