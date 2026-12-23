use frosh::prelude::*;

use crate::app::AppState;

pub fn layout(_ctx: &Context<AppState>, children: Element) -> Element {
    rsx! { div { class: "file-routes", {children} } }
}
