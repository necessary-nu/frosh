use frosh::prelude::*;

#[island]
pub fn Search() -> Element {
    rsx! { input { r#type: "search" } }
}
