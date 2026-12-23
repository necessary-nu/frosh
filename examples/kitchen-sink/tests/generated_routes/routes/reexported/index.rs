use frosh::prelude::*;

use crate::State;

pub async fn page(_ctx: Context<State>) -> Element {
    rsx! { "reexported" }
}
