use frosh::prelude::*;

use crate::State;
use crate::routes::islands::Banner;
use crate::routes::names_slug_all_islands::{Search, TextField, type_size};

pub async fn page(_ctx: Context<State>) -> Element {
    rsx! {
        Banner { text: "root" }
        TextField { name: "email" }
        Search {}
        type_size {}
    }
}
