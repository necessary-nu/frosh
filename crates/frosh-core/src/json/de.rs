//! Reads values as `serde_json::from_value` does.

use std::fmt;

use serde::de::value::MapDeserializer;
use serde::de::{
    Deserialize, DeserializeSeed, Deserializer, EnumAccess, Error, Expected, MapAccess, SeqAccess,
    Unexpected, VariantAccess, Visitor,
};

use super::keys::Key;
use super::{
    Fields, Items, Json, JsonError, JsonRef, KEEPS_DIGITS, NUMBER_NAME, Node, Writer, tag,
};

type Result<T> = std::result::Result<T, JsonError>;

impl<'de> JsonRef<'de> {
    #[cold]
    fn is_not(self, expected: &dyn Expected) -> JsonError {
        let found = match self.node() {
            Node::Null => Unexpected::Unit,
            Node::Bool(value) => Unexpected::Bool(value),
            Node::Unsigned(number) => Unexpected::Unsigned(number),
            Node::Negative(number) => Unexpected::Signed(number),
            Node::Float(number)
            | Node::Digits {
                closest: number, ..
            } => Unexpected::Float(number),
            Node::String(text) => Unexpected::Str(text),
            Node::Array(_) => Unexpected::Seq,
            Node::Object(_) => Unexpected::Map,
        };
        JsonError::invalid_type(found, expected)
    }

    fn number<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Unsigned(number) => visitor.visit_u64(number),
            Node::Negative(number) => visitor.visit_i64(number),
            Node::Float(number) => visitor.visit_f64(number),
            Node::Digits { closest, .. } => visitor.visit_f64(closest),
            _ => Err(self.is_not(&visitor)),
        }
    }

    fn wide_number<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Digits { closest, digits } if KEEPS_DIGITS => {
                if let Ok(number) = digits.parse() {
                    visitor.visit_u128(number)
                } else if let Ok(number) = digits.parse() {
                    visitor.visit_i128(number)
                } else if serde_json::to_string(&closest).is_ok_and(|usual| usual == digits)
                    || closest.to_string() == digits
                {
                    visitor.visit_f64(closest)
                } else {
                    visitor.visit_map(MapDeserializer::new([(NUMBER_NAME, digits)].into_iter()))
                }
            }
            _ => self.number(visitor),
        }
    }
}

fn read_array<'de, V: Visitor<'de>>(mut items: Items<'de>, visitor: V) -> Result<V::Value> {
    let value = visitor.visit_seq(&mut items)?;
    match items.count() {
        0 => Ok(value),
        _ => Err(JsonError::custom("expected fewer elements in the array")),
    }
}

fn read_object<'de, V: Visitor<'de>>(fields: Fields<'de>, visitor: V) -> Result<V::Value> {
    let mut access = FieldAccess {
        fields,
        value: None,
    };
    let value = visitor.visit_map(&mut access)?;
    match access.fields.count() {
        0 => Ok(value),
        _ => Err(JsonError::custom("expected fewer fields in the object")),
    }
}

macro_rules! read_numbers {
    ($using:ident $($method:ident)*) => {
        $(fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            self.$using(visitor)
        })*
    };
}

impl<'de> Deserializer<'de> for JsonRef<'de> {
    type Error = JsonError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Null => visitor.visit_unit(),
            Node::Bool(value) => visitor.visit_bool(value),
            Node::String(text) => visitor.visit_borrowed_str(text),
            Node::Array(items) => read_array(items, visitor),
            Node::Object(fields) => read_object(fields, visitor),
            _ => self.wide_number(visitor),
        }
    }

    read_numbers! {
        number
        deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64
        deserialize_f32 deserialize_f64
    }
    read_numbers! { wide_number deserialize_i128 deserialize_u128 }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Bool(value) => visitor.visit_bool(value),
            _ => Err(self.is_not(&visitor)),
        }
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::String(text) => visitor.visit_borrowed_str(text),
            _ => Err(self.is_not(&visitor)),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::String(text) => visitor.visit_borrowed_str(text),
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Null => visitor.visit_unit(),
            _ => Err(self.is_not(&visitor)),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Array(items) => read_array(items, visitor),
            _ => Err(self.is_not(&visitor)),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: usize,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.node() {
            Node::Object(fields) => read_object(fields, visitor),
            _ => Err(self.is_not(&visitor)),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        match self.node() {
            Node::Array(items) => read_array(items, visitor),
            _ => self.deserialize_map(visitor),
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        let (variant, content) = match self.node() {
            Node::String(variant) => (variant, None),
            Node::Object(mut fields) => match (fields.next(), fields.next()) {
                (Some((variant, content)), None) => (variant, Some(content)),
                _ => return Err(self.is_not(&"map with a single key")),
            },
            _ => return Err(self.is_not(&"string or map")),
        };
        visitor.visit_enum(Variant { variant, content })
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_unit()
    }
}

impl<'de> SeqAccess<'de> for Items<'de> {
    type Error = JsonError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        self.next().map(|item| seed.deserialize(item)).transpose()
    }
}

struct FieldAccess<'de> {
    fields: Fields<'de>,
    /// The field whose key was read last.
    value: Option<(&'de str, JsonRef<'de>)>,
}

impl<'de> MapAccess<'de> for FieldAccess<'de> {
    type Error = JsonError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        self.value = self.fields.next();
        let key = self.value.map(|(key, _)| seed.deserialize(Key(key)));
        key.transpose()
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value> {
        let (key, value) = self.value.take().unwrap_or(("", JsonRef(&[tag::NULL])));
        seed.deserialize(value).map_err(|err| err.in_field(key))
    }
}

struct Variant<'de> {
    variant: &'de str,
    content: Option<JsonRef<'de>>,
}

impl<'de> EnumAccess<'de> for Variant<'de> {
    type Error = JsonError;
    type Variant = Content<'de>;

    fn variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<(T::Value, Content<'de>)> {
        let variant = seed.deserialize(Key(self.variant))?;
        Ok((variant, Content(self.content)))
    }
}

struct Content<'de>(Option<JsonRef<'de>>);

impl<'de> Content<'de> {
    fn expect(self, expected: &str) -> Result<JsonRef<'de>> {
        let missing = || JsonError::invalid_type(Unexpected::UnitVariant, &expected);
        self.0.ok_or_else(missing)
    }
}

impl<'de> VariantAccess<'de> for Content<'de> {
    type Error = JsonError;

    fn unit_variant(self) -> Result<()> {
        self.0.map_or(Ok(()), Deserialize::deserialize)
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value> {
        seed.deserialize(self.expect("newtype variant")?)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value> {
        self.expect("tuple variant")?.deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.expect("struct variant")?.deserialize_map(visitor)
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let mut writer = Writer::default();
        writer.deserialize(deserializer)?;
        Ok(writer.finish())
    }
}

/// Copies the JSON that a deserializer has. It is not always a `JsonRef`: serde
/// buffers what is in a `flatten` or `untagged` type in a form of its own.
impl<'de> DeserializeSeed<'de> for &mut Writer {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> std::result::Result<(), D::Error> {
        from.deserialize_any(self)
    }
}

macro_rules! copy_scalars {
    ($($method:ident $type:ty)*) => {
        $(fn $method<E: Error>(self, value: $type) -> std::result::Result<(), E> {
            serde::Serialize::serialize(&value, self).map_err(E::custom)
        })*
    };
}

impl<'de> Visitor<'de> for &mut Writer {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    copy_scalars! {
        visit_bool bool
        visit_i64 i64
        visit_i128 i128
        visit_u64 u64
        visit_u128 u128
        visit_f64 f64
        visit_str &str
    }

    fn visit_none<E: Error>(self) -> std::result::Result<(), E> {
        self.visit_unit()
    }

    fn visit_some<D: Deserializer<'de>>(self, from: D) -> std::result::Result<(), D::Error> {
        self.deserialize(from)
    }

    fn visit_unit<E: Error>(self) -> std::result::Result<(), E> {
        self.value(JsonRef(&[tag::NULL]));
        Ok(())
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        from: D,
    ) -> std::result::Result<(), D::Error> {
        self.deserialize(from)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> std::result::Result<(), A::Error> {
        let open = self.open(tag::ARRAY);
        while items.next_element_seed(&mut *self)?.is_some() {}
        self.close(open);
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> std::result::Result<(), A::Error> {
        let open = self.open(tag::OBJECT);
        while let Some(key) = fields.next_key::<String>()? {
            self.key(&key);
            fields.next_value_seed(&mut *self)?;
        }
        self.close_object(open);
        Ok(())
    }
}
