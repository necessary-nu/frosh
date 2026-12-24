//! The keys of objects, which are strings, and can stand for other values.

use serde::de::value::BorrowedStrDeserializer;
use serde::de::{Deserializer, Error as _, Unexpected, Visitor};
use serde::forward_to_deserialize_any;
use serde::ser::{Impossible, Serialize, Serializer};

use super::{JsonError, Writer};

type Result<T = ()> = std::result::Result<T, JsonError>;

pub(super) struct Key<'de>(pub(super) &'de str);

macro_rules! read_numeric_keys {
    ($unsigned:ident $signed:ident: $($method:ident)*) => {
        $(fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            if let Ok(number) = self.0.parse() {
                visitor.$unsigned(number)
            } else if let Ok(number) = self.0.parse() {
                visitor.$signed(number)
            } else {
                Err(JsonError::invalid_type(Unexpected::Str(self.0), &visitor))
            }
        })*
    };
    ($visit:ident: $($method:ident)*) => {
        $(fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            match self.0.parse() {
                Ok(value) => visitor.$visit(value),
                Err(_) => Err(JsonError::invalid_type(Unexpected::Str(self.0), &visitor)),
            }
        })*
    };
}

impl<'de> Deserializer<'de> for Key<'de> {
    type Error = JsonError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_borrowed_str(self.0)
    }

    read_numeric_keys! {
        visit_u64 visit_i64:
        deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64
    }
    read_numeric_keys! { visit_u128 visit_i128: deserialize_i128 deserialize_u128 }
    read_numeric_keys! { visit_f64: deserialize_f32 deserialize_f64 }
    read_numeric_keys! { visit_bool: deserialize_bool }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_enum(BorrowedStrDeserializer::new(self.0))
    }

    forward_to_deserialize_any! {
        char str string bytes byte_buf unit unit_struct seq tuple tuple_struct
        map struct identifier ignored_any
    }
}

pub(super) struct KeySerializer<'a>(pub(super) &'a mut Writer);

impl KeySerializer<'_> {
    /// Only an app that has such keys gets the code for this.
    fn float(self, value: impl Into<f64> + Copy + Serialize) -> Result {
        if !value.into().is_finite() {
            let message = "float key must be finite (got NaN or +/-inf)";
            return Err(JsonError::custom(message));
        }
        let digits = serde_json::to_string(&value).map_err(JsonError::custom)?;
        self.serialize_str(&digits)
    }
}

#[cold]
fn not_a_key<T>() -> Result<T> {
    Err(JsonError::custom("key must be a string"))
}

macro_rules! print_keys {
    ($($method:ident $type:ty)*) => {
        $(fn $method(self, value: $type) -> Result {
            self.serialize_str(&value.to_string())
        })*
    };
}

impl Serializer for KeySerializer<'_> {
    type Ok = ();
    type Error = JsonError;
    type SerializeSeq = Impossible<(), JsonError>;
    type SerializeTuple = Impossible<(), JsonError>;
    type SerializeTupleStruct = Impossible<(), JsonError>;
    type SerializeTupleVariant = Impossible<(), JsonError>;
    type SerializeMap = Impossible<(), JsonError>;
    type SerializeStruct = Impossible<(), JsonError>;
    type SerializeStructVariant = Impossible<(), JsonError>;

    print_keys! {
        serialize_bool bool
        serialize_i8 i8
        serialize_i16 i16
        serialize_i32 i32
        serialize_i64 i64
        serialize_i128 i128
        serialize_u8 u8
        serialize_u16 u16
        serialize_u32 u32
        serialize_u64 u64
        serialize_u128 u128
        serialize_char char
    }

    fn serialize_f32(self, value: f32) -> Result {
        self.float(value)
    }

    fn serialize_f64(self, value: f64) -> Result {
        self.float(value)
    }

    fn serialize_str(self, value: &str) -> Result {
        self.0.key(value);
        Ok(())
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result {
        self.serialize_str(variant)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, value: &T) -> Result {
        value.serialize(self)
    }

    fn serialize_bytes(self, _: &[u8]) -> Result {
        not_a_key()
    }

    fn serialize_none(self) -> Result {
        not_a_key()
    }

    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result {
        not_a_key()
    }

    fn serialize_unit(self) -> Result {
        not_a_key()
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result {
        not_a_key()
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result {
        not_a_key()
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq> {
        not_a_key()
    }

    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple> {
        not_a_key()
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct> {
        not_a_key()
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant> {
        not_a_key()
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap> {
        not_a_key()
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct> {
        not_a_key()
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant> {
        not_a_key()
    }
}
