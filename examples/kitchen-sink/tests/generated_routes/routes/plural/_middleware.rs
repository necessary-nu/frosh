use frosh::prelude::*;

use crate::State;

pub fn middlewares() -> Vec<SharedMiddleware<State>> {
    vec![crate::shared::guard()]
}
