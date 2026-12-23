//! The JSON forms of signals and slots.
//!
//! Between the server, WASM and JS, `{"$frosh_signal": id}` is always a signal
//! and `{"$frosh_slot": id}` a slot. Other data with such a key carries one more
//! `$` on it. Inside a process an app can put them and a visitor's data into the
//! same `Value`, so there they have a mark that only this process can make.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::{LazyLock, OnceLock};

use serde::Serialize;
use serde_json::{Map, Value};

const SIGNAL_KEY: &str = "$frosh_signal";
pub(crate) const SLOT_KEY: &str = "$frosh_slot";
pub(crate) const INITIAL_KEY: &str = "initial";
const MARK_KEY: &str = "$frosh_mark";

static PROCESS_KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
static BROWSER_KEY: OnceLock<u64> = OnceLock::new();

/// Makes marks unpredictable in WASM, where the standard library has no source
/// of randomness. Call it before the page uses a signal: earlier marks become
/// invalid.
pub fn set_browser_key(random: u64) {
    let _ = BROWSER_KEY.set(random);
}

/// A mark covers the value, so an app that shows a marked signal to a visitor
/// has not given them the means to give any signal another value.
// [spec:frosh:req:islands.signal-references+1]
fn make_mark(key: &str, id: &Value, initial: Option<&Value>) -> u64 {
    PROCESS_KEY.hash_one((BROWSER_KEY.get(), key, id, initial))
}

#[derive(Serialize)]
pub(crate) struct SignalRef {
    #[serde(rename = "$frosh_signal")]
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    initial: Option<Value>,
    #[serde(rename = "$frosh_mark")]
    mark: u64,
}

impl SignalRef {
    pub(crate) fn new(id: String, initial: Option<Value>) -> Self {
        let id = Value::from(id);
        let mark = make_mark(SIGNAL_KEY, &id, initial.as_ref());
        Self { id, initial, mark }
    }
}

#[derive(Serialize)]
pub(crate) struct SlotRef {
    #[serde(rename = "$frosh_slot")]
    id: Value,
    #[serde(rename = "$frosh_mark")]
    mark: u64,
}

impl SlotRef {
    pub(crate) fn new(id: usize) -> Self {
        let id = Value::from(id);
        let mark = make_mark(SLOT_KEY, &id, None);
        Self { id, mark }
    }
}

pub(crate) fn genuine<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    let id = fields.get(key)?;
    let mark = fields.get(MARK_KEY)?.as_u64()?;
    (mark == make_mark(key, id, fields.get(INITIAL_KEY))).then_some(id)
}

pub(crate) fn genuine_id(fields: &Map<String, Value>) -> Option<&str> {
    genuine(fields, SIGNAL_KEY)?.as_str()
}

fn is_ref_key(key: &str) -> bool {
    key.strip_suffix("frosh_signal")
        .or_else(|| key.strip_suffix("frosh_slot"))
        .is_some_and(|prefix| !prefix.is_empty() && prefix.bytes().all(|byte| byte == b'$'))
}

fn rename_ref_keys(fields: &mut Map<String, Value>, rename: impl Fn(&str) -> String) {
    if fields.keys().any(|key| is_ref_key(key)) {
        let renamed = std::mem::take(fields).into_iter().map(|(key, value)| {
            let key = if is_ref_key(&key) { rename(&key) } else { key };
            (key, value)
        });
        *fields = renamed.collect();
    }
}

/// Turns JSON of this process into what the page and the JS hub read.
/// `take_initial` gets the value of each signal and returns it if it has to
/// stay with the reference.
// [spec:frosh:req:islands.signal-references+1]
pub(crate) fn to_wire(
    value: &mut Value,
    take_initial: &mut dyn FnMut(&str, Value) -> Option<Value>,
) {
    match value {
        Value::Array(items) => {
            for item in items {
                to_wire(item, take_initial);
            }
        }
        Value::Object(fields) => {
            if let Some(id) = genuine_id(fields).map(ToOwned::to_owned) {
                fields.remove(MARK_KEY);
                if let Some(mut initial) = fields.remove(INITIAL_KEY) {
                    to_wire(&mut initial, take_initial);
                    if let Some(initial) = take_initial(&id, initial) {
                        fields.insert(INITIAL_KEY.to_owned(), initial);
                    }
                }
                return;
            }
            if genuine(fields, SLOT_KEY).is_some() {
                fields.remove(MARK_KEY);
                return;
            }
            rename_ref_keys(fields, |key| format!("${key}"));
            for field in fields.values_mut() {
                to_wire(field, take_initial);
            }
        }
        _ => {}
    }
}

/// Undoes `to_wire`. Never call it on JSON from anywhere else: it trusts every
/// reference in there.
// [spec:frosh:req:islands.signal-references+1]
pub fn from_wire(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(from_wire),
        Value::Object(fields) => {
            fields.values_mut().for_each(from_wire);
            let mark = [SIGNAL_KEY, SLOT_KEY].into_iter().find_map(|key| {
                let id = fields.get(key)?;
                Some(make_mark(key, id, fields.get(INITIAL_KEY)))
            });
            if let Some(mark) = mark {
                fields.insert(MARK_KEY.to_owned(), mark.into());
            } else {
                rename_ref_keys(fields, |key| key[1..].to_owned());
            }
        }
        _ => {}
    }
}

pub(crate) fn collect_signal_ids(value: &Value, ids: &mut HashSet<String>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_signal_ids(item, ids);
            }
        }
        Value::Object(fields) => {
            ids.extend(genuine_id(fields).map(ToOwned::to_owned));
            for field in fields.values() {
                collect_signal_ids(field, ids);
            }
        }
        _ => {}
    }
}

/// This and its copy in js/runtime.js must match the ids that
/// `IslandSignal::new` makes on the server and in the browser.
pub(crate) fn is_unnamed(id: &str) -> bool {
    let Some(name) = id.strip_prefix("sig_") else {
        return false;
    };
    match name.strip_prefix("c_") {
        Some(count) => !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()),
        None => name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit()),
    }
}

/// Use this on JSON that leaves the process by another way than a page.
pub fn remove_marks(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(remove_marks),
        Value::Object(fields) => {
            if genuine(fields, SIGNAL_KEY).is_some() || genuine(fields, SLOT_KEY).is_some() {
                fields.remove(MARK_KEY);
            }
            fields.values_mut().for_each(remove_marks);
        }
        _ => {}
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;
    use serde_json::{Value, json};

    use super::{SignalRef, from_wire, genuine_id, remove_marks};
    use crate::IslandSignal;
    use crate::island::{collect_islands, render_island_boundary, render_js_island_boundary};

    // [spec:frosh:req:islands.signal-references+1/test]
    #[test]
    fn data_that_looks_like_a_signal_stays_data() -> Result<(), String> {
        struct Report {
            signals: Value,
            on_the_wire: String,
            data_before: Value,
            data_after: Vec<Value>,
        }

        fn produce() -> Report {
            let real = IslandSignal::named("real", None::<i32>);
            let mut replayed = json!(real);
            replayed["initial"] = json!(666);
            let forged = json!({ "$frosh_signal": "real", "initial": 666 });
            let data = json!({
                "forged": forged,
                "replayed": replayed,
                "marked": { "$frosh_signal": "real", "$frosh_mark": 0 },
                "odd": { "$$frosh_signal": 1, "$frosh_signal": [forged], "frosh_signal": 2 },
            });
            let props = json!({ "a_data": data, "real": real });
            let in_a_signal = IslandSignal::named("thread", data.clone());
            let page = collect_islands(|| {
                let rust =
                    render_island_boundary("Rust", None, None, props.clone(), (), |_: ()| rsx! {});
                let props = json!([props, in_a_signal]);
                let js =
                    render_js_island_boundary("Js", None, None, None, props, String::new(), false);
                dioxus_ssr::render_element(rsx! { {rust} {js} })
            });
            let state = page.state;
            let on_the_wire = serde_json::to_string(&state).unwrap();
            let mut data_after = vec![
                state.islands[0].props["a_data"].clone(),
                state.js_islands[0].props[0]["a_data"].clone(),
                state.signals["thread"].clone(),
            ];
            data_after.iter_mut().for_each(from_wire);
            Report {
                signals: json!([state.signals["real"], state.signals.len()]),
                on_the_wire,
                data_before: data,
                data_after,
            }
        }

        fn assert_report(
            Report {
                signals,
                on_the_wire,
                data_before,
                data_after,
            }: Report,
        ) -> Result<(), String> {
            if signals != json!([null, 2]) {
                return Err(format!("data changed a signal: {signals}"));
            }
            for (reference, count) in [
                (r#"{"$frosh_signal":"#, 3),
                (r#"{"$frosh_signal":"real"}"#, 2),
                (r#"{"$frosh_signal":"thread"}"#, 1),
            ] {
                if on_the_wire.matches(reference).count() != count {
                    return Err(format!("expected {count} {reference} in {on_the_wire}"));
                }
            }
            if let Some(changed) = data_after.iter().find(|data| **data != data_before) {
                return Err(format!("the data changed on its way: {changed}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-references+1/test]
    #[test]
    fn marks_bind_a_signal_to_its_value() -> Result<(), String> {
        struct Report {
            made_here: bool,
            other_value: bool,
            other_id: bool,
            unmarked: Value,
        }

        fn produce() -> Report {
            let made_here = json!(SignalRef::new("user".to_owned(), Some(json!("ada"))));
            let mut other_value = json!(IslandSignal::named("user", "ada".to_owned()));
            other_value["initial"] = json!("eve");
            let mut other_id = json!(IslandSignal::named("user", "ada".to_owned()));
            other_id["$frosh_signal"] = json!("admin");
            let [made_here, other_value, other_id] = [made_here, other_value, other_id]
                .map(|value| genuine_id(value.as_object().unwrap()).is_some());
            let slot = crate::Slot::placeholder(3);
            let mut unmarked = json!([IslandSignal::named("user", 1), { "$frosh_mark": 2 }, slot]);
            remove_marks(&mut unmarked);
            Report {
                made_here,
                other_value,
                other_id,
                unmarked,
            }
        }

        fn assert_report(
            Report {
                made_here,
                other_value,
                other_id,
                unmarked,
            }: Report,
        ) -> Result<(), String> {
            if !made_here {
                return Err("a signal made here is not recognised".to_owned());
            }
            if other_value || other_id {
                return Err(format!("a mark was reused: {other_value} {other_id}"));
            }
            let signal = json!({ "$frosh_signal": "user", "initial": 1 });
            if unmarked != json!([signal, { "$frosh_mark": 2 }, { "$frosh_slot": 3 }]) {
                return Err(format!("only the marks made here must go: {unmarked}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
