//! The JSON that the client keeps: the values of signals, and the props of
//! islands.
//!
//! `serde_json` would put a parser and code that prints floats into every
//! client, and the browser has both. `frosh-client` lets it do that work, and
//! exchanges bytes with it, which serde reads and writes here.

mod de;
mod error;
mod keys;
mod ser;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

pub use error::JsonError;
use serde::de::DeserializeOwned;
use serde::ser::{Serialize, SerializeStruct, Serializer};

/// Whether the app has turned on `preserve_order` in `serde_json`, which then
/// applies to page JSON too. Only the size of a type tells.
const KEEPS_ORDER: bool =
    size_of::<serde_json::Map<String, u8>>() != size_of::<BTreeMap<String, u8>>();

/// The same for `arbitrary_precision`, where a number can have any digits.
pub const KEEPS_DIGITS: bool = size_of::<serde_json::Number>() == size_of::<String>();

/// `serde_json` then writes each number as a struct that has this name, and a
/// field with the same one for the digits.
const NUMBER_NAME: &str = "$serde_json::private::Number";

/// Each value is one of these bytes and what is said of it, little-endian.
/// `json_bridge.rs` in `frosh-client` has the same list in JS.
pub(crate) mod tag {
    pub const NULL: u8 = 0;
    pub const FALSE: u8 = 1;
    pub const TRUE: u8 = 2;
    /// A `u64`.
    pub const UNSIGNED: u8 = 3;
    /// An `i64` below zero.
    pub const NEGATIVE: u8 = 4;
    /// An `f64`.
    pub const FLOAT: u8 = 5;
    /// The closest `f64`, and the count and the bytes of the digits. With
    /// `KEEPS_DIGITS` this is each number that is no integer of 64 bits.
    pub const DIGITS: u8 = 6;
    /// The count of the bytes that follow, as a `u32`. So for the next two.
    pub const STRING: u8 = 7;
    /// One value after the other.
    pub const ARRAY: u8 = 8;
    /// The count and the bytes of a key, then its value, and so on.
    pub const OBJECT: u8 = 9;
}

/// The byte that tells what it is, and the count.
const HEADER: usize = 5;

/// One value. A clone shares its bytes.
///
/// The keys of an object are sorted as in a `serde_json::Map`, because a
/// `HashMap` lists its own in any order. So equal values have equal bytes.
// [spec:frosh:req:islands.client-json]
#[derive(Clone)]
pub struct Json(Arc<[u8]>);

impl PartialEq for Json {
    fn eq(&self, other: &Self) -> bool {
        let is_same = |json: &Self, other: &Self| json.0 == other.0;
        is_same(self, other) || (KEEPS_ORDER && is_same(&self.sorted(), &other.sorted()))
    }
}

impl Json {
    pub fn of<T: Serialize + ?Sized>(value: &T) -> Result<Self, JsonError> {
        let mut writer = Writer::default();
        value.serialize(&mut writer)?;
        Ok(writer.finish())
    }

    pub fn read<T: DeserializeOwned>(&self) -> Result<T, JsonError> {
        T::deserialize(self.as_ref())
    }

    pub fn as_ref(&self) -> JsonRef<'_> {
        JsonRef(&self.0)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    fn sorted(&self) -> Self {
        let mut writer = Writer::default();
        writer.sorted_value(self.as_ref());
        writer.finish()
    }
}

impl Default for Json {
    fn default() -> Self {
        JsonRef(&[tag::NULL]).into()
    }
}

impl fmt::Debug for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_ref().fmt(f)
    }
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_ref().serialize(serializer)
    }
}

/// The bytes of one value. It reads as `T::deserialize(value)`.
#[derive(Clone, Copy, Hash)]
pub struct JsonRef<'a>(&'a [u8]);

pub(crate) enum Node<'a> {
    Null,
    Bool(bool),
    Unsigned(u64),
    Negative(i64),
    Float(f64),
    Digits { closest: f64, digits: &'a str },
    String(&'a str),
    Array(Items<'a>),
    Object(Fields<'a>),
}

impl<'a> JsonRef<'a> {
    pub(crate) fn node(self) -> Node<'a> {
        let (&kind, content) = self.0.split_first().unwrap_or((&tag::NULL, &[]));
        match kind {
            tag::FALSE => Node::Bool(false),
            tag::TRUE => Node::Bool(true),
            tag::UNSIGNED => Node::Unsigned(u64::from_le_bytes(chunk(content))),
            tag::NEGATIVE => Node::Negative(i64::from_le_bytes(chunk(content))),
            tag::FLOAT => Node::Float(f64::from_le_bytes(chunk(content))),
            tag::DIGITS if KEEPS_DIGITS => Node::Digits {
                closest: f64::from_le_bytes(chunk(content)),
                digits: take_text(&mut content.get(8..).unwrap_or_default()).unwrap_or_default(),
            },
            tag::STRING => Node::String(take_text(&mut { content }).unwrap_or_default()),
            tag::ARRAY => Node::Array(Items(content.get(4..).unwrap_or_default())),
            tag::OBJECT => Node::Object(Fields(content.get(4..).unwrap_or_default())),
            _ => Node::Null,
        }
    }

    pub(crate) fn as_str(self) -> Option<&'a str> {
        match self.node() {
            Node::String(text) => Some(text),
            _ => None,
        }
    }
}

/// The bytes must come from `as_bytes`, or from the parser in `frosh-client`.
impl<'a> From<&'a [u8]> for JsonRef<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }
}

impl From<JsonRef<'_>> for Json {
    fn from(value: JsonRef<'_>) -> Self {
        Self(value.0.into())
    }
}

impl fmt::Debug for JsonRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.node() {
            Node::Null => f.write_str("null"),
            Node::Bool(value) => value.fmt(f),
            Node::Unsigned(number) => number.fmt(f),
            Node::Negative(number) => number.fmt(f),
            Node::Float(number) => number.fmt(f),
            Node::Digits { digits, .. } => f.write_str(digits),
            Node::String(text) => text.fmt(f),
            Node::Array(items) => f.debug_list().entries(items).finish(),
            Node::Object(fields) => f.debug_map().entries(fields).finish(),
        }
    }
}

impl Serialize for JsonRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.node() {
            Node::Null => serializer.serialize_unit(),
            Node::Bool(value) => serializer.serialize_bool(value),
            Node::Unsigned(number) => serializer.serialize_u64(number),
            Node::Negative(number) => serializer.serialize_i64(number),
            Node::Float(number) => serializer.serialize_f64(number),
            Node::Digits { digits, .. } => {
                let mut number = serializer.serialize_struct(NUMBER_NAME, 1)?;
                number.serialize_field(NUMBER_NAME, digits)?;
                number.end()
            }
            Node::String(text) => serializer.serialize_str(text),
            Node::Array(items) => serializer.collect_seq(items),
            Node::Object(fields) => serializer.collect_map(fields),
        }
    }
}

fn chunk<const N: usize>(bytes: &[u8]) -> [u8; N] {
    bytes.first_chunk().copied().unwrap_or([0; N])
}

/// Reads a count of bytes that begins at `start`.
fn count(bytes: &[u8], start: usize) -> usize {
    let bytes = bytes.get(start..).unwrap_or_default();
    u32::from_le_bytes(chunk(bytes)) as usize
}

fn take<'a>(bytes: &mut &'a [u8], size: usize) -> Option<&'a [u8]> {
    let (taken, rest) = bytes.split_at_checked(size)?;
    *bytes = rest;
    Some(taken)
}

fn take_text<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
    let size = count(bytes, 0);
    take(bytes, 4)?;
    str::from_utf8(take(bytes, size)?).ok()
}

fn take_value<'a>(bytes: &mut &'a [u8]) -> Option<JsonRef<'a>> {
    let (&kind, content) = bytes.split_first()?;
    let size = match kind {
        tag::UNSIGNED | tag::NEGATIVE | tag::FLOAT => 9,
        tag::DIGITS => 13 + count(content, 8),
        tag::STRING | tag::ARRAY | tag::OBJECT => HEADER + count(content, 0),
        _ => 1,
    };
    take(bytes, size).map(JsonRef)
}

#[derive(Clone)]
pub(crate) struct Items<'a>(&'a [u8]);

impl<'a> Iterator for Items<'a> {
    type Item = JsonRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        take_value(&mut self.0)
    }
}

#[derive(Clone)]
pub(crate) struct Fields<'a>(&'a [u8]);

impl<'a> Iterator for Fields<'a> {
    type Item = (&'a str, JsonRef<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        Some((take_text(&mut self.0)?, take_value(&mut self.0)?))
    }
}

impl<'a> Fields<'a> {
    pub(crate) fn get(&self, key: &str) -> Option<JsonRef<'a>> {
        let mut fields = self.clone();
        fields.find_map(|(name, value)| (name == key).then_some(value))
    }
}

#[derive(Default)]
pub(crate) struct Writer(Vec<u8>);

/// Where an array or an object began.
pub(crate) struct Open(usize);

impl Writer {
    pub(crate) fn finish(self) -> Json {
        Json(self.0.into())
    }

    pub(crate) fn value(&mut self, value: JsonRef<'_>) {
        self.0.extend_from_slice(value.0);
    }

    pub(crate) fn number(&mut self, kind: u8, bytes: &[u8]) {
        self.0.push(kind);
        self.0.extend_from_slice(bytes);
    }

    pub(crate) fn key(&mut self, key: &str) {
        self.0.extend_from_slice(&(key.len() as u32).to_le_bytes());
        self.0.extend_from_slice(key.as_bytes());
    }

    pub(crate) fn open(&mut self, kind: u8) -> Open {
        self.number(kind, &[0; 4]);
        Open(self.0.len())
    }

    pub(crate) fn close(&mut self, Open(start): Open) {
        let count = (self.0.len() - start) as u32;
        self.0[start - 4..start].copy_from_slice(&count.to_le_bytes());
    }

    /// Of two fields with one key the last counts, as in `serde_json`.
    pub(crate) fn close_object(&mut self, open: Open) {
        if KEEPS_ORDER {
            self.close_in_order(open);
        } else {
            self.close_sorted(open);
        }
    }

    fn close_in_order(&mut self, open: Open) {
        let written = self.0.split_off(open.0);
        let mut places = BTreeMap::new();
        let mut fields = Vec::new();
        for (key, value) in Fields(&written) {
            let place = *places.entry(key).or_insert(fields.len());
            if place == fields.len() {
                fields.push((key, value));
            } else {
                fields[place] = (key, value);
            }
        }
        for (key, value) in fields {
            self.key(key);
            self.value(value);
        }
        self.close(open);
    }

    fn close_sorted(&mut self, open: Open) {
        // As the server and most maps have them.
        if Fields(&self.0[open.0..]).is_sorted_by(|(key, _), (next, _)| key < next) {
            self.close(open);
            return;
        }
        let written = self.0.split_off(open.0);
        let mut fields = BTreeMap::new();
        for (key, value) in Fields(&written) {
            fields.insert(key, value);
        }
        for (key, value) in fields {
            self.key(key);
            self.value(value);
        }
        self.close(open);
    }

    fn sorted_value(&mut self, value: JsonRef<'_>) {
        match value.node() {
            Node::Array(items) => {
                let open = self.open(tag::ARRAY);
                for item in items {
                    self.sorted_value(item);
                }
                self.close(open);
            }
            Node::Object(fields) => {
                let open = self.open(tag::OBJECT);
                for (key, field) in fields {
                    self.key(key);
                    self.sorted_value(field);
                }
                self.close_sorted(open);
            }
            _ => self.value(value),
        }
    }
}
