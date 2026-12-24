//! `serde_json` writes the page and tells here what the client has to make of
//! it. These also hold with the features of `serde_json` that change its JSON:
//! `cargo test -p frosh-core --features
//! serde_json/preserve_order,serde_json/arbitrary_precision`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Debug;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Json, KEEPS_ORDER, Writer, tag};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Unit;

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Meters(u32);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Pair(i8, String);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Rate(f64);

impl Eq for Rate {}

impl PartialOrd for Rate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Point {
    x: f64,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Size {
    Small,
    ExtraLarge,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum External {
    Nothing,
    One(u64),
    Two(u8, f32),
    Named { at: Point },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
enum Internal {
    Nothing,
    At(Point),
    Named { id: u64 },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    Nothing,
    One(i64),
    Two(u8, char),
    Named { id: u64 },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Untagged {
    Integer(i64),
    Float(f64),
    Text(String),
    Point(Point),
    List(Vec<Untagged>),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Flattened {
    id: u64,
    #[serde(flatten)]
    at: Point,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Debug, PartialEq)]
struct Bytes(Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Bytes;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("bytes")
            }

            fn visit_str<E>(self, text: &str) -> Result<Bytes, E> {
                Ok(Bytes(text.into()))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut items: A,
            ) -> Result<Bytes, A::Error> {
                let bytes = std::iter::from_fn(|| items.next_element().transpose());
                bytes.collect::<Result<_, _>>().map(Bytes)
            }
        }

        deserializer.deserialize_byte_buf(Visitor)
    }
}

fn text_of(json: &Json) -> String {
    json.read::<Value>().unwrap().to_string()
}

// [spec:frosh:req:islands.client-json/test]
#[test]
fn values_of_any_type_arrive_as_they_were() -> Result<(), String> {
    struct Report {
        changed: Vec<String>,
    }

    fn check<T: Serialize + DeserializeOwned + Debug>(value: T, changed: &mut Vec<String>) {
        let Ok(page) = serde_json::to_value(&value) else {
            if let Ok(own) = Json::of(&value) {
                changed.push(format!("{value:?} has no JSON, and became {own:?}"));
            }
            return;
        };
        let expected: T = serde_json::from_value(page.clone()).unwrap();
        let page_text = page.to_string();
        let sent = Json::of(&page).unwrap();
        let own = Json::of(&value).unwrap();
        for json in [&sent, &own] {
            let read = json.read::<T>().map_err(|err| err.to_string());
            if format!("{read:?}") != format!("Ok({expected:?})") {
                changed.push(format!("{expected:?} became {read:?}"));
            }
            if text_of(json) != page_text {
                changed.push(format!("{page_text} became {}", text_of(json)));
            }
        }
        if sent != own {
            changed.push(format!("{value:?} differs from its own JSON"));
        }
    }

    fn produce() -> Report {
        let mut changed = Vec::new();
        let point = |x| Point {
            x,
            label: Some("\u{feff}\u{0}\"\\ 🦀 </script>".to_owned()),
        };
        check((), &mut changed);
        check(Unit, &mut changed);
        check([true, false], &mut changed);
        check(
            (
                0u8,
                u64::MAX,
                i64::MIN,
                9_007_199_254_740_993u64,
                -9_007_199_254_740_993i64,
            ),
            &mut changed,
        );
        check(
            (
                u128::from(u64::MAX),
                i128::from(i64::MIN),
                i128::from(u64::MAX),
            ),
            &mut changed,
        );
        check(
            [
                0.0,
                -0.0,
                1.0,
                0.1,
                1e21,
                5e-324,
                f64::MAX,
                -1.5e300,
                9.007199254740993e15,
            ],
            &mut changed,
        );
        check([0.1f32, 16_777_216.0, f32::MIN_POSITIVE], &mut changed);
        check(('é', '"', String::new(), "a\nb".to_owned()), &mut changed);
        check((Meters(3), Pair(-1, "x".to_owned())), &mut changed);
        check([Some(1), None], &mut changed);
        check([Some(f64::NAN), Some(f64::NEG_INFINITY)], &mut changed);
        check([Some(f32::NAN), Some(0.1)], &mut changed);
        check(u128::from(u64::MAX) + 1, &mut changed);
        check(i128::from(i64::MIN) - 1, &mut changed);
        check(Some(Some(Vec::<u8>::new())), &mut changed);
        check(Bytes(vec![0, 1, 255]), &mut changed);
        check(Bytes(Vec::new()), &mut changed);
        check(point(1.0), &mut changed);
        check([Size::Small, Size::ExtraLarge], &mut changed);
        check(
            vec![
                External::Nothing,
                External::One(u64::MAX),
                External::Two(1, 0.5),
                External::Named { at: point(2.0) },
            ],
            &mut changed,
        );
        check(
            vec![
                Internal::Nothing,
                Internal::At(point(0.5)),
                Internal::Named { id: 9 },
            ],
            &mut changed,
        );
        check(
            vec![
                Adjacent::Nothing,
                Adjacent::One(i64::MIN),
                Adjacent::Two(1, 'x'),
                Adjacent::Named { id: u64::MAX },
            ],
            &mut changed,
        );
        check(
            BTreeMap::from([(10u64, "ten"), (2, "two")].map(|(k, v)| (k, v.to_owned()))),
            &mut changed,
        );
        check(
            BTreeMap::from([(i128::MIN, 1), (i128::MAX, 2)]),
            &mut changed,
        );
        check(BTreeMap::from([(true, 1), (false, 2)]), &mut changed);
        check(
            BTreeMap::from(
                [
                    1.0,
                    -0.5,
                    0.1,
                    1e-4,
                    1e-5,
                    -1.5e-7,
                    1e15,
                    1e16,
                    1.2345678901234568e17,
                    1.5e300,
                ]
                .map(|rate| (Rate(rate), ())),
            ),
            &mut changed,
        );
        check(BTreeMap::from([(Rate(f64::NAN), 1)]), &mut changed);
        check(BTreeMap::from([('b', 1), ('a', 2)]), &mut changed);
        check(
            BTreeMap::from([(Size::Small, 1), (Size::ExtraLarge, 2)]),
            &mut changed,
        );
        check(HashMap::from([(Meters(1), ())]), &mut changed);
        check(
            json!({ "z": [1, 2.5, "a", null], "a": { "$frosh_signal": 1 } }),
            &mut changed,
        );
        let rest = json!({ "more": 1.0, "list": [u64::MAX, "x"], "none": null });
        check(
            Flattened {
                id: u64::MAX,
                at: point(3.0),
                rest: serde_json::from_value(rest).unwrap(),
            },
            &mut changed,
        );
        check(
            vec![
                Untagged::Integer(1),
                Untagged::Float(1.0),
                Untagged::Text("1".to_owned()),
                Untagged::Point(point(1.0)),
                Untagged::List(vec![Untagged::Integer(i64::MIN), Untagged::Float(-0.0)]),
            ],
            &mut changed,
        );
        Report { changed }
    }

    fn assert_report(Report { changed }: Report) -> Result<(), String> {
        match changed.is_empty() {
            true => Ok(()),
            false => Err(changed.join("\n")),
        }
    }

    assert_report(produce())
}

// [spec:frosh:req:islands.client-json/test]
#[test]
fn mismatches_are_those_of_serde_json() -> Result<(), String> {
    struct Report {
        compared: usize,
        differences: Vec<String>,
    }

    fn compare<T: DeserializeOwned + Debug>(report: &mut Report, documents: &[Value]) {
        for document in documents {
            let expected = serde_json::from_value::<T>(document.clone());
            let found = Json::of(document).unwrap().read::<T>();
            let is_same = match (&expected, &found) {
                (Ok(expected), Ok(found)) => format!("{expected:?}") == format!("{found:?}"),
                (expected, found) => expected.is_err() && found.is_err(),
            };
            if !is_same {
                let name = std::any::type_name::<T>();
                let difference = format!("{document} as {name}: {expected:?}, and not {found:?}");
                report.differences.push(difference);
            }
            report.compared += 1;
        }
    }

    fn produce() -> Report {
        let documents = [
            json!(null),
            json!(true),
            json!(0),
            json!(300),
            json!(-1),
            json!(u64::MAX),
            json!(i64::MIN),
            json!(1.0),
            json!(0.5),
            json!(1e300),
            json!(""),
            json!("a"),
            json!("small"),
            json!("Nothing"),
            json!("One"),
            json!([]),
            json!([1]),
            json!([1, "a"]),
            json!([1, "a", 2]),
            json!([1.0, null]),
            json!([null]),
            json!({}),
            json!({ "x": 1 }),
            json!({ "x": 1.5, "label": null, "more": [1] }),
            json!({ "x": "1", "label": "b" }),
            json!({ "Nothing": null }),
            json!({ "Nothing": 1 }),
            json!({ "One": 1 }),
            json!({ "One": 1, "Two": [1, 1] }),
            json!({ "Two": [1, 0.5] }),
            json!({ "Two": [1] }),
            json!({ "Two": 1 }),
            json!({ "Named": { "at": { "x": 1.0 } } }),
            json!({ "Named": [{ "x": 1.0 }] }),
            json!({ "kind": "At", "x": 1.0 }),
            json!({ "kind": "Named" }),
            json!({ "c": 1, "t": "One" }),
            json!({ "t": "Nothing" }),
            json!({ "1": 1, "-2": 2 }),
            json!({ "1": 1, "x": 2 }),
            json!({ "300": 1 }),
            json!({ "true": 1 }),
            json!({ "0.5": 1 }),
            json!({ "small": 1 }),
        ];
        let mut report = Report {
            compared: 0,
            differences: Vec::new(),
        };
        compare::<()>(&mut report, &documents);
        compare::<Unit>(&mut report, &documents);
        compare::<bool>(&mut report, &documents);
        compare::<u8>(&mut report, &documents);
        compare::<i64>(&mut report, &documents);
        compare::<u128>(&mut report, &documents);
        compare::<i128>(&mut report, &documents);
        compare::<f32>(&mut report, &documents);
        compare::<f64>(&mut report, &documents);
        compare::<char>(&mut report, &documents);
        compare::<String>(&mut report, &documents);
        compare::<Bytes>(&mut report, &documents);
        compare::<Option<u8>>(&mut report, &documents);
        compare::<Meters>(&mut report, &documents);
        compare::<Pair>(&mut report, &documents);
        compare::<Vec<Option<u8>>>(&mut report, &documents);
        compare::<(u8, String)>(&mut report, &documents);
        compare::<[u8; 1]>(&mut report, &documents);
        compare::<Point>(&mut report, &documents);
        compare::<Size>(&mut report, &documents);
        compare::<External>(&mut report, &documents);
        compare::<Adjacent>(&mut report, &documents);
        compare::<BTreeMap<String, Value>>(&mut report, &documents);
        compare::<BTreeMap<i8, u8>>(&mut report, &documents);
        compare::<BTreeMap<u128, u8>>(&mut report, &documents);
        compare::<BTreeMap<bool, u8>>(&mut report, &documents);
        compare::<BTreeMap<char, u8>>(&mut report, &documents);
        compare::<BTreeMap<Rate, u8>>(&mut report, &documents);
        compare::<BTreeMap<Size, u8>>(&mut report, &documents);
        compare::<BTreeMap<Option<u16>, u8>>(&mut report, &documents);
        compare::<Value>(&mut report, &documents);
        compare::<Internal>(&mut report, &documents);
        compare::<Untagged>(&mut report, &documents);
        compare::<Flattened>(&mut report, &documents);
        report
    }

    fn assert_report(
        Report {
            compared,
            differences,
        }: Report,
    ) -> Result<(), String> {
        if compared < 1000 {
            return Err(format!("only {compared} pairs were compared"));
        }
        match differences.is_empty() {
            true => Ok(()),
            false => Err(differences.join("\n")),
        }
    }

    assert_report(produce())
}

// [spec:frosh:req:islands.client-json/test]
#[test]
fn errors_name_the_field_and_the_type() -> Result<(), String> {
    struct Report {
        errors: Vec<String>,
    }

    fn error<T: DeserializeOwned + Debug>(document: Value) -> String {
        let json = Json::of(&document).unwrap();
        json.read::<T>().unwrap_err().to_string()
    }

    fn produce() -> Report {
        type Props = HashMap<String, Vec<External>>;
        Report {
            errors: vec![
                error::<Flattened>(json!({ "id": "7", "x": 1.0 })),
                error::<BTreeMap<String, i32>>(json!({ "level": 0.5 })),
                error::<BTreeMap<String, u8>>(json!({ "level": 300 })),
                error::<Props>(json!({ "parts": [{ "Named": { "at": {} } }] })),
                error::<Props>(json!({ "parts": ["Other"] })),
                error::<Vec<u8>>(json!({ "0": 1 })),
                error::<bool>(json!(null)),
                Json::of(&HashMap::from([((), 1)])).unwrap_err().to_string(),
                Json::of(&BTreeMap::from([(1, HashMap::from([(None::<u8>, 1)]))]))
                    .unwrap_err()
                    .to_string(),
            ],
        }
    }

    fn assert_report(Report { errors }: Report) -> Result<(), String> {
        let expected = [
            "`id`: invalid type: string \"7\", expected u64",
            "`level`: invalid type: floating point number, expected i32",
            "`level`: invalid value: integer `300`, expected u8",
            "`parts`: `at`: missing field `x`",
            "`parts`: unknown variant `Other`, expected one of `Nothing`, `One`, `Two`, `Named`",
            "invalid type: map, expected a sequence",
            "invalid type: null, expected a boolean",
            "key must be a string",
            "key must be a string",
        ];
        match errors == expected {
            true => Ok(()),
            false => Err(errors.join("\n")),
        }
    }

    assert_report(produce())
}

// [spec:frosh:req:islands.client-json/test]
#[test]
fn equal_values_have_equal_json() -> Result<(), String> {
    #[derive(Serialize)]
    struct Overlap {
        id: u8,
        #[serde(flatten)]
        rest: BTreeMap<&'static str, u8>,
    }

    struct Report {
        maps: Vec<bool>,
        lists: bool,
        integer_and_float: bool,
        overlap: [String; 2],
        in_order: String,
        sorted: String,
    }

    fn written(close: fn(&mut Writer, super::Open)) -> String {
        let mut writer = Writer::default();
        let open = writer.open(tag::OBJECT);
        for (key, value) in [("b", 1), ("10", 2), ("9", 3), ("b", 4)] {
            writer.key(key);
            value.serialize(&mut writer).unwrap();
        }
        close(&mut writer, open);
        format!("{:?}", writer.finish())
    }

    fn produce() -> Report {
        let map = |keys: &mut dyn Iterator<Item = u32>| {
            let map: HashMap<u32, HashSet<u32>> = keys.map(|key| (key, [key].into())).collect();
            Json::of(&map).unwrap()
        };
        let overlap = Overlap {
            id: 1,
            rest: [("id", 2), ("a", 3)].into(),
        };
        Report {
            maps: (0..20)
                .map(|_| map(&mut (0..50)) == map(&mut (0..50).rev()))
                .collect(),
            lists: Json::of(&[1, 2]).unwrap() == Json::of(&[2, 1]).unwrap(),
            integer_and_float: Json::of(&1).unwrap() == Json::of(&1.0).unwrap(),
            overlap: [
                text_of(&Json::of(&overlap).unwrap()),
                serde_json::to_value(&overlap).unwrap().to_string(),
            ],
            in_order: written(Writer::close_in_order),
            sorted: written(Writer::close_sorted),
        }
    }

    fn assert_report(
        Report {
            maps,
            lists,
            integer_and_float,
            overlap: [overlap, expected],
            in_order,
            sorted,
        }: Report,
    ) -> Result<(), String> {
        if maps.contains(&false) {
            return Err("the order of a HashMap counts".to_owned());
        }
        if lists || integer_and_float {
            return Err("values that differ in serde_json are equal".to_owned());
        }
        if overlap != expected {
            return Err(format!("expected {expected}, got {overlap}"));
        }
        if in_order != r#"{"b": 4, "10": 2, "9": 3}"# || sorted != r#"{"10": 2, "9": 3, "b": 4}"# {
            return Err(format!("{in_order}, and sorted {sorted}"));
        }
        if KEEPS_ORDER != (expected.find("id") < expected.find("\"a")) {
            return Err(format!("KEEPS_ORDER is wrong about {expected}"));
        }
        Ok(())
    }

    assert_report(produce())
}
