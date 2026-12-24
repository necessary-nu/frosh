//! Leaves the parsing and printing of JSON to the browser. `frosh_core::json`
//! reads and writes the bytes that go between the two.

use frosh_core::ClientState;
use frosh_core::json::{JsonRef, KEEPS_DIGITS};
use wasm_bindgen::JsValue;

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
// `mod tag` in frosh_core::json says what the bytes are.
const [NULL, FALSE, TRUE, UNSIGNED, NEGATIVE, FLOAT, DIGITS, STRING, ARRAY, OBJECT] = Array(10).keys();

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { ignoreBOM: true });

const isLarge = (number) => Number.isInteger(number) && !Number.isSafeInteger(number);

// JSON.parse makes another number of 9007199254740993, and an integer of 1.0. Such
// a number goes through it as a string that begins with `mark`. So does a key like
// "10", which an object would move to its start.
//
// The pattern takes strings in pieces, each up to the next escape or the end, and
// so finds no number in one. It repeats nothing that could fill a stack.
function parseExactly(text, mark) {
    const marked = text.replace(/"(\d+":)|(?:"|\\.)[^"\\]*"?|-?\d[\d.eE+-]*/g, (token, key) => {
        if (key) return `"${mark}${key}`;
        if (token[0] === '"' || token[0] === "\\") return token;
        const number = Number(token);
        return String(number) === token && !isLarge(number) ? token : `"${mark}${token}"`;
    });
    return JSON.parse(marked);
}

function bytesOf(text, keepsDigits) {
    // The text cannot know it, so nothing in there passes for a number.
    const mark = crypto.getRandomValues(new Uint32Array(3)).join();
    // JSON needs the most room for short numbers: `0,` becomes nine bytes.
    const bytes = new Uint8Array(text.length * 5 + 16);
    const view = new DataView(bytes.buffer);
    let at = 0;
    const putText = (string) => {
        const { written } = encoder.encodeInto(string, bytes.subarray(at + 4));
        view.setUint32(at, written, true);
        at += 4 + written;
    };
    const putNumber = (kind, type, number) => {
        bytes[at] = kind;
        view[`set${type}`](at + 1, number, true);
        at += 9;
    };
    const putOther = (number, digits) => {
        putNumber(keepsDigits ? DIGITS : FLOAT, "Float64", number);
        if (keepsDigits) putText(digits);
    };
    const putInteger = (number) => {
        if (BigInt.asUintN(64, number) === number) putNumber(UNSIGNED, "BigUint64", number);
        else if (BigInt.asIntN(64, number) === number) putNumber(NEGATIVE, "BigInt64", number);
        else putOther(Number(number), String(number));
    };
    const putMarked = (token) => {
        if (/[.e]/i.test(token)) putOther(Number(token), token);
        else putInteger(BigInt(token));
    };
    const putAll = (kind, items, putItem) => {
        bytes[at] = kind;
        at += 5;
        const start = at;
        items.forEach(putItem);
        view.setUint32(start - 4, at - start, true);
    };
    const putField = ([key, value]) => {
        putText(key.startsWith(mark) ? key.slice(mark.length) : key);
        putValue(value);
    };
    const putValue = (value) => {
        if (value === null) bytes[at++] = NULL;
        else if (typeof value === "boolean") bytes[at++] = value ? TRUE : FALSE;
        else if (Number.isInteger(value)) putInteger(BigInt(value));
        else if (typeof value === "number") putOther(value, String(value));
        else if (Array.isArray(value)) putAll(ARRAY, value, putValue);
        else if (typeof value === "object") putAll(OBJECT, Object.entries(value), putField);
        else if (value.startsWith(mark)) putMarked(value.slice(mark.length));
        else {
            bytes[at++] = STRING;
            putText(value);
        }
    };
    putValue(parseExactly(text, mark));
    return bytes.subarray(0, at);
}

// `source` is JSON text, or the script that holds it.
export function bytes_of(source, keeps_digits) {
    try {
        const text = source.textContent ?? source;
        return text.trim() ? bytesOf(text, keeps_digits) : new Uint8Array();
    } catch (err) {
        throw String(err);
    }
}

export function value_of(bytes) {
    const view = new DataView(bytes.buffer, bytes.byteOffset);
    let at = 0;
    const readNumber = (type, size) => {
        at += size;
        return Number(view[`get${type}`](at - size, true));
    };
    const readText = () => {
        const size = readNumber("Uint32", 4);
        at += size;
        return decoder.decode(bytes.subarray(at - size, at));
    };
    const readValue = () => {
        const kind = bytes[at++];
        switch (kind) {
            case NULL:
                return null;
            case FALSE:
            case TRUE:
                return kind === TRUE;
            case UNSIGNED:
                return readNumber("BigUint64", 8);
            case NEGATIVE:
                return readNumber("BigInt64", 8);
            case FLOAT:
                return readNumber("Float64", 8);
            case DIGITS: {
                const closest = readNumber("Float64", 8);
                readText();
                return closest;
            }
            case STRING:
                return readText();
        }
        const size = readNumber("Uint32", 4);
        const end = at + size;
        const items = [];
        while (at < end) items.push(kind === ARRAY ? readValue() : [readText(), readValue()]);
        return kind === ARRAY ? items : Object.fromEntries(items);
    };
    return readValue();
}
"#)]
extern "C" {
    #[wasm_bindgen(catch)]
    fn bytes_of(source: &JsValue, keeps_digits: bool) -> Result<Vec<u8>, JsValue>;
    /// What `JSON.parse` would make of the same JSON.
    pub(crate) fn value_of(bytes: &[u8]) -> JsValue;
}

/// The bytes that become a `JsonRef`, of JSON text.
// [spec:frosh:req:islands.client-json]
pub(crate) fn parse(source: &JsValue) -> Result<Vec<u8>, String> {
    let bytes = bytes_of(source, KEEPS_DIGITS);
    bytes.map_err(|error| error.as_string().unwrap_or_default())
}

/// Reads the state of a page from its text, or from the script that holds it.
pub(crate) fn parse_state(source: &JsValue) -> Result<ClientState, String> {
    let bytes = parse(source)?;
    Ok(ClientState::read(JsonRef::from(&*bytes)))
}

#[cfg(test)]
mod wasm_tests {
    use frosh_core::json::JsonRef;
    use serde_json::Value;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_test::wasm_bindgen_test as test;
    use web_sys::js_sys::JSON;

    use super::{parse, parse_state, value_of};

    fn read(text: &str) -> Result<Vec<u8>, String> {
        parse(&JsValue::from(text))
    }

    // [spec:frosh:req:islands.client-json/test]
    #[test]
    fn the_browser_reads_what_serde_json_wrote() -> Result<(), String> {
        const TEXTS: [&str; 10] = [
            "[0, -1, 9007199254740991, 9007199254740992, 9007199254740993, 18446744073709551615]",
            "[-9007199254740993, -9223372036854775808, -9223372036854775809, 18446744073709551616]",
            // JS prints this one unchanged, although it holds another.
            "[1152921504606847000, -1152921504606847000]",
            "[1.0, -0.0, 0.0, 1.5, 0.1, 100000000000000000000, 1e16, 1e21, 1E5, 1e+5, 10.50]",
            "[5e-324, 2.2250738585072014e-308, 1.7976931348623157e308, 1e-7, 0.30000000000000004]",
            r#"["9007199254740993", "1.0", "\"1.0", "\\", 1.0, "\\\"9007199254740993\\", 1.0]"#,
            "[\"\u{feff}\u{feff}x\", \"\\ud83e\\udd80🦀é\\u0000\\n<\\/script>\", \"\"]",
            r#"{"10": 1, "9": {"1": 1.0}, "a": [], "1.0": {}, "": null, "__proto__": {"toString": 1}}"#,
            r#"{"a\"1": 1.0, "9007199254740993": true, "b": false, "-1": "x", "007": 7}"#,
            "3",
        ];

        struct Report {
            in_rust: Vec<[String; 2]>,
            in_js: Vec<[Option<String>; 2]>,
            blank: usize,
            broken: Result<Vec<u8>, String>,
        }

        fn produce() -> Report {
            let texts = TEXTS.map(|text| (text, read(text).unwrap()));
            let in_rust = texts.iter().map(|(text, bytes)| {
                let expected: Value = serde_json::from_str(text).unwrap();
                let found = serde_json::to_value(JsonRef::from(&**bytes)).unwrap();
                [expected.to_string(), found.to_string()]
            });
            let in_js = texts.iter().map(|(text, bytes)| {
                [JSON::parse(text).unwrap(), value_of(bytes)]
                    .map(|value| JSON::stringify(&value).ok()?.as_string())
            });
            Report {
                in_rust: in_rust.collect(),
                in_js: in_js.collect(),
                blank: parse_state(&" ".into()).unwrap().islands.len(),
                broken: read("{invalid"),
            }
        }

        fn assert_report(
            Report {
                in_rust,
                in_js,
                blank,
                broken,
            }: Report,
        ) -> Result<(), String> {
            for [expected, found] in in_rust {
                if found != expected {
                    return Err(format!("Rust got {found} for {expected}"));
                }
            }
            for [expected, found] in in_js {
                if found != expected {
                    return Err(format!("JS got {found:?} for {expected:?}"));
                }
            }
            if blank != 0
                || !broken
                    .as_ref()
                    .is_err_and(|err| err.contains("SyntaxError"))
            {
                return Err(format!("{blank} islands in no state, and {broken:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
