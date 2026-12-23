use frosh::prelude::*;

use super::super::label::label;

#[island]
pub fn TextField(name: String) -> Element {
    rsx! { label { {label(&name)} input { name } } }
}
