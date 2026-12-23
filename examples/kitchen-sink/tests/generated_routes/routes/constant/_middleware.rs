use frosh::prelude::*;

use crate::State;

#[allow(non_upper_case_globals)]
pub static middleware: fn() -> SharedMiddleware<State> = crate::shared::guard;
