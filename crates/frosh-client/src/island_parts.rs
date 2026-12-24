//! Gets the code of islands that `frosh build` cut out of the module.

use wasm_bindgen::prelude::wasm_bindgen;
use web_sys::js_sys::Promise;

use crate::registry::IslandRegistry;

#[wasm_bindgen(inline_js = r#"
// Answers a promise if the code of the island is not in the main module.
export function load_part(name) {
    return window.__froshLoadIsland?.(name);
}
"#)]
extern "C" {
    fn load_part(name: &str) -> Option<Promise>;
}

/// The islands whose code may be in files of its own.
#[derive(Default)]
pub(crate) struct IslandParts {
    names: &'static [&'static str],
    register: Option<fn(&str, &IslandRegistry)>,
}

impl IslandParts {
    pub(crate) fn new(names: &'static [&'static str], register: fn(&str, &IslandRegistry)) -> Self {
        let register = Some(register);
        Self { names, register }
    }

    /// Answers nothing for an island that was not cut out, or is not one of the app.
    // [spec:frosh:req:islands.load-on-use]
    pub(crate) fn load(&self, name: &str) -> Option<Promise> {
        self.names
            .contains(&name)
            .then(|| load_part(name))
            .flatten()
    }

    /// Calls the code of the island, which traps until that has been loaded.
    pub(crate) fn register(&self, name: &str, registry: &IslandRegistry) {
        if let Some(register) = self.register {
            register(name, registry);
        }
    }
}
