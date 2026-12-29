use frosh::prelude::*;

use crate::State;

pub async fn page(_ctx: Context<State>) -> Element {
    rsx! { "listed" }
}

pub async fn sitemap(_ctx: Context<State>) -> Vec<String> {
    (1..=2).map(|id| format!("/listed/{id}")).collect()
}
