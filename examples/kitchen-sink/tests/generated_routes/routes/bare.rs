use frosh::prelude::*;

use crate::State;

pub fn config() -> RouteConfig {
    RouteConfig {
        skip_app_wrapper: true,
        skip_inherited_layouts: true,
    }
}

pub async fn page(_ctx: Context<State>) -> Element {
    rsx! { "bare" }
}
