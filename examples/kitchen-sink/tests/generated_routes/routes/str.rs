use frosh::prelude::*;

use crate::State;

pub async fn get(_ctx: Context<State>) -> &'static str {
    "str"
}
