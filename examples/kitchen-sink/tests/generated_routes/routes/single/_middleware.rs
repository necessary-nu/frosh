use frosh::prelude::*;

use crate::State;

pub fn middleware() -> SharedMiddleware<State> {
    crate::shared::guard()
}
