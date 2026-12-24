//! The JSON forms of signals and slots.
//!
//! Between the server, WASM and JS, `{"$frosh_signal": id}` is always a signal
//! and `{"$frosh_slot": id}` a slot. Other data with such a key carries one more
//! `$` on it. Inside a process an app can put them and a visitor's data into the
//! same value, so there they have a mark that only this process can make.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::{LazyLock, OnceLock};

use serde::{Serialize, Serializer};

#[cfg(not(target_arch = "wasm32"))]
pub use self::page::remove_marks;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use self::page::to_wire as to_page;
use crate::json::{Fields, Json, JsonError, JsonRef, Node, Writer, tag};

pub(crate) const SIGNAL_KEY: &str = "$frosh_signal";
pub(crate) const SLOT_KEY: &str = "$frosh_slot";
const INITIAL_KEY: &str = "initial";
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
fn make_mark(key: &str, id: JsonRef<'_>, initial: Option<JsonRef<'_>>) -> u64 {
    PROCESS_KEY.hash_one((BROWSER_KEY.get(), key, id, initial))
}

/// Serializes the signal or slot that `key` and `id` name.
pub(crate) fn serialize_ref<S: Serializer>(
    serializer: S,
    key: &'static str,
    id: &impl Serialize,
    initial: Option<Json>,
) -> Result<S::Ok, S::Error> {
    let make = || -> Result<Json, JsonError> {
        let id = Json::of(id)?;
        let mark = make_mark(key, id.as_ref(), initial.as_ref().map(Json::as_ref));
        let mut writer = Writer::default();
        let open = writer.open(tag::OBJECT);
        writer.key(key);
        writer.value(id.as_ref());
        if let Some(initial) = &initial {
            writer.key(INITIAL_KEY);
            writer.value(initial.as_ref());
        }
        writer.key(MARK_KEY);
        writer.number(tag::UNSIGNED, &mark.to_le_bytes());
        writer.close_object(open);
        Ok(writer.finish())
    };
    let reference = make().map_err(serde::ser::Error::custom)?;
    reference.serialize(serializer)
}

/// The signal or slot, as `key` tells, that `value` is, with the value that a
/// signal brings along.
pub(crate) fn read_ref<'a>(
    value: JsonRef<'a>,
    key: &str,
) -> Option<(JsonRef<'a>, Option<JsonRef<'a>>)> {
    let Node::Object(fields) = value.node() else {
        return None;
    };
    Some((genuine(&fields, key)?, fields.get(INITIAL_KEY)))
}

fn genuine<'a>(fields: &Fields<'a>, key: &str) -> Option<JsonRef<'a>> {
    let id = fields.get(key)?;
    let Node::Unsigned(mark) = fields.get(MARK_KEY)?.node() else {
        return None;
    };
    (mark == make_mark(key, id, fields.get(INITIAL_KEY))).then_some(id)
}

fn genuine_id<'a>(fields: &Fields<'a>) -> Option<&'a str> {
    genuine(fields, SIGNAL_KEY)?.as_str()
}

fn is_ref_key(key: &str) -> bool {
    key.strip_suffix("frosh_signal")
        .or_else(|| key.strip_suffix("frosh_slot"))
        .is_some_and(|prefix| !prefix.is_empty() && prefix.bytes().all(|byte| byte == b'$'))
}

/// Turns JSON of this process into what the JS hub reads. `take_initial` gets
/// the value of each signal and returns it if it has to stay with the reference.
// [spec:frosh:req:islands.signal-references+1]
pub(crate) fn to_wire(
    value: JsonRef<'_>,
    take_initial: &mut dyn FnMut(&str, Json) -> Option<Json>,
) -> Json {
    let mut writer = Writer::default();
    write_wire(value, take_initial, &mut writer);
    writer.finish()
}

fn write_wire(
    value: JsonRef<'_>,
    take_initial: &mut dyn FnMut(&str, Json) -> Option<Json>,
    writer: &mut Writer,
) {
    match value.node() {
        Node::Array(items) => {
            let open = writer.open(tag::ARRAY);
            for item in items {
                write_wire(item, take_initial, writer);
            }
            writer.close(open);
        }
        Node::Object(fields) => {
            let signal = genuine_id(&fields);
            let is_ref = signal.is_some() || genuine(&fields, SLOT_KEY).is_some();
            let open = writer.open(tag::OBJECT);
            for (key, field) in fields {
                if !is_ref {
                    if is_ref_key(key) {
                        writer.key(&["$", key].concat());
                    } else {
                        writer.key(key);
                    }
                    write_wire(field, take_initial, writer);
                } else if let (Some(id), INITIAL_KEY) = (signal, key) {
                    let initial = to_wire(field, take_initial);
                    if let Some(initial) = take_initial(id, initial) {
                        writer.key(key);
                        writer.value(initial.as_ref());
                    }
                } else if key != MARK_KEY {
                    writer.key(key);
                    writer.value(field);
                }
            }
            writer.close_object(open);
        }
        _ => writer.value(value),
    }
}

/// Undoes `to_wire`. Never call it on JSON from anywhere else: it trusts every
/// reference in there.
// [spec:frosh:req:islands.signal-references+1]
pub fn from_wire(value: JsonRef<'_>) -> Json {
    let mut writer = Writer::default();
    read_wire(value, &mut writer);
    writer.finish()
}

fn read_wire(value: JsonRef<'_>, writer: &mut Writer) {
    match value.node() {
        Node::Array(items) => {
            let open = writer.open(tag::ARRAY);
            for item in items {
                read_wire(item, writer);
            }
            writer.close(open);
        }
        Node::Object(fields) => {
            let is_named = |(key, _): &(&str, _)| [SIGNAL_KEY, SLOT_KEY].contains(key);
            let reference = fields.clone().find(is_named);
            let mut initial = None;
            let open = writer.open(tag::OBJECT);
            for (key, field) in fields {
                if reference.is_none() && is_ref_key(key) {
                    writer.key(&key[1..]);
                } else {
                    writer.key(key);
                }
                if key == INITIAL_KEY && reference.is_some() {
                    let field = initial.insert(from_wire(field));
                    writer.value(field.as_ref());
                } else {
                    read_wire(field, writer);
                }
            }
            if let Some((key, id)) = reference {
                let mark = make_mark(key, id, initial.as_ref().map(Json::as_ref));
                writer.key(MARK_KEY);
                writer.number(tag::UNSIGNED, &mark.to_le_bytes());
            }
            writer.close_object(open);
        }
        _ => writer.value(value),
    }
}

pub(crate) fn collect_signal_ids(value: JsonRef<'_>, ids: &mut HashSet<String>) {
    match value.node() {
        Node::Array(items) => {
            for item in items {
                collect_signal_ids(item, ids);
            }
        }
        Node::Object(fields) => {
            ids.extend(genuine_id(&fields).map(ToOwned::to_owned));
            for (_, field) in fields {
                collect_signal_ids(field, ids);
            }
        }
        _ => {}
    }
}

/// Slots differ in every response, also where they have the same id.
pub fn names_slots(value: JsonRef<'_>) -> bool {
    match value.node() {
        Node::Array(mut items) => items.any(names_slots),
        Node::Object(mut fields) => {
            fields.any(|(key, field)| key == SLOT_KEY || names_slots(field))
        }
        _ => false,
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

/// The same for what the server renders, which `serde_json` writes.
#[cfg(not(target_arch = "wasm32"))]
mod page {
    use serde_json::{Map, Value};

    use super::{INITIAL_KEY, MARK_KEY, SIGNAL_KEY, SLOT_KEY, is_ref_key, make_mark};
    use crate::json::Json;

    fn genuine<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
        let id = fields.get(key)?;
        let mark = fields.get(MARK_KEY)?.as_u64()?;
        let initial = fields.get(INITIAL_KEY).map(Json::of).transpose().ok()?;
        let expected = make_mark(
            key,
            Json::of(id).ok()?.as_ref(),
            initial.as_ref().map(Json::as_ref),
        );
        (mark == expected).then_some(id)
    }

    /// Turns the props of islands into what the page has. `take_initial` gets
    /// the value of each signal and returns it if it has to stay with the
    /// reference.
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
                let signal = genuine(fields, SIGNAL_KEY).and_then(Value::as_str);
                if let Some(id) = signal.map(ToOwned::to_owned) {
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
                if fields.keys().any(|key| is_ref_key(key)) {
                    let renamed = std::mem::take(fields).into_iter().map(|(key, value)| {
                        let key = if is_ref_key(&key) {
                            format!("${key}")
                        } else {
                            key
                        };
                        (key, value)
                    });
                    *fields = renamed.collect();
                }
                for field in fields.values_mut() {
                    to_wire(field, take_initial);
                }
            }
            _ => {}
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
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;
    use serde_json::{Value, json};

    use super::{SIGNAL_KEY, from_wire, read_ref, remove_marks};
    use crate::IslandSignal;
    use crate::island::{collect_islands, render_island_boundary, render_js_island_boundary};
    use crate::json::Json;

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
            let data_after = [
                &state.islands[0].props["a_data"],
                &state.js_islands[0].props[0]["a_data"],
                &state.signals["thread"],
            ];
            let data_after = data_after.map(|data| {
                let data = Json::of(data).unwrap();
                from_wire(data.as_ref()).read().unwrap()
            });
            Report {
                signals: json!([state.signals["real"], state.signals.len()]),
                on_the_wire,
                data_before: data,
                data_after: data_after.to_vec(),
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
            let made_here = json!(IslandSignal::named("user", "ada".to_owned()));
            let mut other_value = json!(IslandSignal::named("user", "ada".to_owned()));
            other_value["initial"] = json!("eve");
            let mut other_id = json!(IslandSignal::named("user", "ada".to_owned()));
            other_id["$frosh_signal"] = json!("admin");
            let [made_here, other_value, other_id] =
                [made_here, other_value, other_id].map(|value| {
                    let value = Json::of(&value).unwrap();
                    read_ref(value.as_ref(), SIGNAL_KEY).is_some()
                });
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
