use frosh::prelude::*;

use crate::State;

#[allow(non_upper_case_globals)]
pub const layout: fn(&Context<State>, Element) -> Element = crate::shared::frame;
