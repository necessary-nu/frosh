use frosh::prelude::*;

use crate::State;

#[inline]
#[must_use]
pub(super) fn middlewares() -> Vec<SharedMiddleware<State>> {
    vec![crate::shared::guard()]
}
