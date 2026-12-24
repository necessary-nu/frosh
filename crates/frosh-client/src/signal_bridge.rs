use frosh_core::json::JsonRef;
use frosh_core::{replace_signals_from_state, write_hub_signal_from_external};
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

use crate::json_bridge::{parse, parse_state, value_of};

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
export function notify_js_signal_hub(id, value) {
    if (window.__froshSignals) {
        window.__froshSignals.notifyFromWasm(id, value);
    } else {
        // The first JS island may arrive later. Its hub starts from these.
        (window.__froshSignalValues ??= new Map()).set(id, value);
    }
}

export function random_key() {
    return crypto.getRandomValues(new BigUint64Array(1))[0];
}

export function install_wasm_signal_bridge(write, replace, restore) {
    window.__froshWasmWriteSignal = write;
    window.__froshWasmReplaceSignals = replace;
    const held = window.__froshHeldSignals;
    delete window.__froshHeldSignals;
    for (const state of new Set(held?.values())) restore(state);
}
"#)]
extern "C" {
    fn notify_js_signal_hub(id: &str, value: JsValue);
    fn random_key() -> u64;
    fn install_wasm_signal_bridge(write: &JsValue, replace: &JsValue, restore: &JsValue);
}

// [spec:frosh:req:islands.js-island]
pub(crate) fn install_signal_bridge() {
    frosh_core::signal_ref::set_browser_key(random_key());
    frosh_core::set_external_signal_notifier(|id, value| {
        notify_js_signal_hub(id, value_of(value.as_bytes()));
    });
    let writer = Closure::<dyn Fn(String, JsValue)>::new(|id: String, value_json: JsValue| {
        if let Ok(value) = parse(&value_json) {
            write_hub_signal_from_external(&id, JsonRef::from(&*value));
        }
    });
    let replacer = Closure::<dyn Fn(JsValue)>::new(|state_json: JsValue| {
        if let Ok(state) = parse_state(&state_json) {
            replace_signals_from_state(&state);
        }
    });
    let restorer = Closure::<dyn Fn(JsValue)>::new(|state_json: JsValue| {
        for (id, value) in parse_state(&state_json).unwrap_or_default().signals {
            write_hub_signal_from_external(&id, value.as_ref());
        }
    });
    install_wasm_signal_bridge(writer.as_ref(), replacer.as_ref(), restorer.as_ref());
    writer.forget();
    replacer.forget();
}

#[cfg(test)]
mod wasm_tests {
    use frosh_core::ClientState;
    use wasm_bindgen_test::wasm_bindgen_test as test;

    use crate::registry::{IslandRegistry, install_global_registry};

    #[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
export function hold_signals(first_state, second_state) {
    window.__froshHeldSignals = new Map([["first", first_state], ["second", second_state]]);
}

export function replace_signals(state) {
    window.__froshWasmReplaceSignals(state);
}
"#)]
    extern "C" {
        fn hold_signals(first_state: &str, second_state: &str);
        fn replace_signals(state: &str);
    }

    #[test]
    fn wasm_bridge_takes_the_page_signals() -> Result<(), String> {
        struct Report {
            held: [Option<i32>; 2],
            nested: Option<frosh_core::IslandSignal<i32>>,
            hydrated: Option<usize>,
        }

        fn produce() -> Report {
            let unnamed = frosh_core::IslandSignal::new(3).id().to_owned();
            hold_signals(
                &format!(r#"{{"signals":{{"{unnamed}":3}}}}"#),
                r#"{"signals":{"held":3}}"#,
            );
            install_global_registry(IslandRegistry::default());
            let held = ["held", &unnamed].map(frosh_core::read_hub_signal);
            replace_signals(r#"{"signals":{"nested":{"$frosh_signal":"held"}}}"#);
            let page = web_sys::window().and_then(|window| window.document());
            let hydrated = page.and_then(|page| {
                let state = ClientState::default();
                IslandRegistry::default().hydrate_in_root(&page, state).ok()
            });
            Report {
                hydrated,
                held,
                nested: frosh_core::read_hub_signal("nested"),
            }
        }

        fn assert_report(
            Report {
                held,
                nested,
                hydrated,
            }: Report,
        ) -> Result<(), String> {
            if hydrated != Some(0) {
                return Err(format!("no island to hydrate, and got {hydrated:?}"));
            }
            if held != [Some(3); 2] || nested.as_ref().map(|signal| signal.get()) != Some(3) {
                return Err(format!("a page's signals are lost: {held:?} {nested:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
