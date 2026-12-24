//! Writes values as `serde_json::to_value` does.

use std::fmt::Display;

use serde::Serializer;
use serde::ser::{self, Error, Serialize};

use super::keys::KeySerializer;
use super::{Fields, HEADER, JsonError, KEEPS_DIGITS, NUMBER_NAME, Open, Writer, tag};

type Result<T = ()> = std::result::Result<T, JsonError>;

pub(crate) struct Compound<'a> {
    writer: &'a mut Writer,
    open: Open,
    /// The object around a variant's fields, which has the variant as its key.
    variant: Option<Open>,
    is_number: bool,
}

impl<'a> Compound<'a> {
    fn open(writer: &'a mut Writer, kind: u8, variant: Option<&str>) -> Result<Self> {
        let variant = variant.map(|variant| writer.open_variant(variant));
        let open = writer.open(kind);
        Ok(Self {
            writer,
            open,
            variant,
            is_number: false,
        })
    }

    fn close_array(self) -> Result {
        self.writer.close(self.open);
        self.variant
            .into_iter()
            .for_each(|open| self.writer.close(open));
        Ok(())
    }

    fn close_object(self) -> Result {
        if KEEPS_DIGITS && self.is_number {
            return self.writer.close_number(self.open);
        }
        self.writer.close_object(self.open);
        self.variant
            .into_iter()
            .for_each(|open| self.writer.close(open));
        Ok(())
    }
}

impl Writer {
    fn float(&mut self, value: impl Into<f64> + Copy + Serialize) -> Result {
        let number: f64 = value.into();
        if !number.is_finite() {
            self.0.push(tag::NULL);
        } else if KEEPS_DIGITS {
            self.digits(&serde_json::to_string(&value).map_err(JsonError::custom)?)?;
        } else {
            self.number(tag::FLOAT, &number.to_le_bytes());
        }
        Ok(())
    }

    fn wide_integer(&mut self, number: impl Display) -> Result {
        if !KEEPS_DIGITS {
            return Err(JsonError::custom("number out of range"));
        }
        self.digits(&number.to_string())
    }

    fn digits(&mut self, digits: &str) -> Result {
        if let Ok(integer) = digits.parse::<u64>() {
            return self.serialize_u64(integer);
        }
        if let Ok(integer) = digits.parse::<i64>() {
            return self.serialize_i64(integer);
        }
        let closest: f64 = digits.parse().map_err(JsonError::custom)?;
        self.number(tag::DIGITS, &closest.to_le_bytes());
        self.key(digits);
        Ok(())
    }

    /// Puts the number in place of the struct that `serde_json` wrote it as.
    fn close_number(&mut self, open: Open) -> Result {
        let written = self.0.split_off(open.0);
        self.0.truncate(open.0 - HEADER);
        let digits = Fields(&written)
            .next()
            .and_then(|(_, digits)| digits.as_str());
        self.digits(digits.unwrap_or_default())
    }

    fn open_variant(&mut self, variant: &str) -> Open {
        let open = self.open(tag::OBJECT);
        self.key(variant);
        open
    }
}

impl<'a> Serializer for &'a mut Writer {
    type Ok = ();
    type Error = JsonError;
    type SerializeSeq = Compound<'a>;
    type SerializeTuple = Compound<'a>;
    type SerializeTupleStruct = Compound<'a>;
    type SerializeTupleVariant = Compound<'a>;
    type SerializeMap = Compound<'a>;
    type SerializeStruct = Compound<'a>;
    type SerializeStructVariant = Compound<'a>;

    fn serialize_bool(self, value: bool) -> Result {
        self.0.push(if value { tag::TRUE } else { tag::FALSE });
        Ok(())
    }

    fn serialize_i8(self, value: i8) -> Result {
        self.serialize_i64(value.into())
    }

    fn serialize_i16(self, value: i16) -> Result {
        self.serialize_i64(value.into())
    }

    fn serialize_i32(self, value: i32) -> Result {
        self.serialize_i64(value.into())
    }

    fn serialize_i64(self, value: i64) -> Result {
        let is_negative = value < 0;
        let kind = if is_negative {
            tag::NEGATIVE
        } else {
            tag::UNSIGNED
        };
        self.number(kind, &value.to_le_bytes());
        Ok(())
    }

    fn serialize_i128(self, value: i128) -> Result {
        if let Ok(value) = i64::try_from(value) {
            self.serialize_i64(value)
        } else if let Ok(value) = u64::try_from(value) {
            self.serialize_u64(value)
        } else {
            self.wide_integer(value)
        }
    }

    fn serialize_u8(self, value: u8) -> Result {
        self.serialize_u64(value.into())
    }

    fn serialize_u16(self, value: u16) -> Result {
        self.serialize_u64(value.into())
    }

    fn serialize_u32(self, value: u32) -> Result {
        self.serialize_u64(value.into())
    }

    fn serialize_u64(self, value: u64) -> Result {
        self.number(tag::UNSIGNED, &value.to_le_bytes());
        Ok(())
    }

    fn serialize_u128(self, value: u128) -> Result {
        match u64::try_from(value) {
            Ok(value) => self.serialize_u64(value),
            Err(_) => self.wide_integer(value),
        }
    }

    fn serialize_f32(self, value: f32) -> Result {
        self.float(value)
    }

    fn serialize_f64(self, value: f64) -> Result {
        self.float(value)
    }

    fn serialize_char(self, value: char) -> Result {
        self.serialize_str(value.encode_utf8(&mut [0; 4]))
    }

    fn serialize_str(self, value: &str) -> Result {
        self.0.push(tag::STRING);
        self.key(value);
        Ok(())
    }

    fn serialize_bytes(self, value: &[u8]) -> Result {
        self.collect_seq(value)
    }

    fn serialize_none(self) -> Result {
        self.serialize_unit()
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result {
        self.0.push(tag::NULL);
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result {
        self.serialize_unit()
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result {
        self.serialize_str(variant)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, value: &T) -> Result {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result {
        let open = self.open_variant(variant);
        value.serialize(&mut *self)?;
        self.close(open);
        Ok(())
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Compound<'a>> {
        Compound::open(self, tag::ARRAY, None)
    }

    fn serialize_tuple(self, _: usize) -> Result<Compound<'a>> {
        Compound::open(self, tag::ARRAY, None)
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Compound<'a>> {
        Compound::open(self, tag::ARRAY, None)
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Compound<'a>> {
        Compound::open(self, tag::ARRAY, Some(variant))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Compound<'a>> {
        Compound::open(self, tag::OBJECT, None)
    }

    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Compound<'a>> {
        let mut compound = Compound::open(self, tag::OBJECT, None)?;
        compound.is_number = name == NUMBER_NAME;
        Ok(compound)
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Compound<'a>> {
        Compound::open(self, tag::OBJECT, Some(variant))
    }
}

macro_rules! write_elements {
    ($($trait:ident $method:ident)*) => {
        $(impl ser::$trait for Compound<'_> {
            type Ok = ();
            type Error = JsonError;

            fn $method<T: ?Sized + Serialize>(&mut self, value: &T) -> Result {
                value.serialize(&mut *self.writer)
            }

            fn end(self) -> Result {
                self.close_array()
            }
        })*
    };
}

write_elements! {
    SerializeSeq serialize_element
    SerializeTuple serialize_element
    SerializeTupleStruct serialize_field
    SerializeTupleVariant serialize_field
}

macro_rules! write_fields {
    ($($trait:ident)*) => {
        $(impl ser::$trait for Compound<'_> {
            type Ok = ();
            type Error = JsonError;

            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                key: &'static str,
                value: &T,
            ) -> Result {
                self.writer.key(key);
                value.serialize(&mut *self.writer)
            }

            fn end(self) -> Result {
                self.close_object()
            }
        })*
    };
}

write_fields! { SerializeStruct SerializeStructVariant }

impl ser::SerializeMap for Compound<'_> {
    type Ok = ();
    type Error = JsonError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result {
        key.serialize(KeySerializer(self.writer))
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result {
        value.serialize(&mut *self.writer)
    }

    fn end(self) -> Result {
        self.close_object()
    }
}
