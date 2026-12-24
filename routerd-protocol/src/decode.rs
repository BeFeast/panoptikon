//! Strict JSON decoding with typed errors.
//!
//! `serde_json` reports every failure as text and silently keeps the last of two
//! duplicate keys. The contract needs an error code, a JSON Pointer and a refusal
//! instead, so bytes are first parsed into a checked [`Value`] and then
//! deserialized through [`ValueDe`], whose error type keeps the cause.

use std::fmt;

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, IntoDeserializer, MapAccess, SeqAccess,
    Unexpected, Visitor,
};
use serde::{forward_to_deserialize_any, Deserialize};
use serde_json::{Map, Number, Value};

use crate::common::{ErrorCode, ProtocolError, MAX_SAFE_INTEGER};

/// A type that can be decoded from untrusted JSON.
pub trait Wire: DeserializeOwned {
    /// Runs on the raw value, before unknown fields are looked for.
    fn precheck(_value: &Value) -> Result<(), ProtocolError> {
        Ok(())
    }

    /// Cross-field rules that the types alone do not express.
    fn validate(&self) -> Result<(), ProtocolError> {
        Ok(())
    }

    fn from_value(value: Value) -> Result<Self, ProtocolError> {
        Self::precheck(&value)?;
        let decoded: Self = decode_value(value)?;
        decoded.validate()?;
        Ok(decoded)
    }

    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        Self::from_value(parse(bytes)?)
    }
}

/// Parse one JSON text. Any failure here is `bad_frame`.
pub(crate) fn parse(bytes: &[u8]) -> Result<Value, ProtocolError> {
    serde_json::from_slice::<Strict>(bytes)
        .map(|strict| strict.0)
        .map_err(|e| {
            // The parser's own text can quote input, so only its position is used.
            ProtocolError::new(
                ErrorCode::BadFrame,
                format!(
                    "invalid JSON, duplicate key or integer out of range at line {} column {}",
                    e.line(),
                    e.column()
                ),
            )
        })
}

struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StrictVisitor).map(Strict)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        if v > MAX_SAFE_INTEGER {
            return Err(E::custom("integer out of range"));
        }
        Ok(v.into())
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        if v.unsigned_abs() > MAX_SAFE_INTEGER {
            return Err(E::custom("integer out of range"));
        }
        Ok(v.into())
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("number out of range"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }
    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(Strict(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(key) = access.next_key::<String>()? {
            let Strict(value) = access.next_value()?;
            if map.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate object key"));
            }
        }
        Ok(Value::Object(map))
    }
}

/// Marks an `unknown_field` name that is already a JSON Pointer, see [`rethrow`].
const POINTER: &[&str] = &["\0pointer"];

/// Failure inside [`ValueDe`]. Messages never repeat input: a password sent in the
/// place of a secret reference must not end up in a log.
#[derive(Debug)]
pub(crate) struct DecodeError {
    code: ErrorCode,
    path: String,
    message: String,
}

impl DecodeError {
    fn invalid(message: String) -> Self {
        Self {
            code: ErrorCode::SchemaInvalid,
            path: String::new(),
            message,
        }
    }

    fn within(mut self, token: &str) -> Self {
        self.path = format!("/{}{}", escape(token), self.path);
        self
    }
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "at {}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for DecodeError {}

impl de::Error for DecodeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::invalid(msg.to_string())
    }
    fn invalid_type(_: Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self::invalid(format!("wrong type, expected {expected}"))
    }
    fn invalid_value(_: Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self::invalid(format!("invalid value, expected {expected}"))
    }
    fn unknown_variant(_: &str, expected: &'static [&'static str]) -> Self {
        Self::invalid(format!(
            "unsupported value, expected one of: {}",
            expected.join(", ")
        ))
    }
    fn unknown_field(field: &str, expected: &'static [&'static str]) -> Self {
        Self {
            code: ErrorCode::UnknownField,
            path: if expected == POINTER {
                field.to_owned()
            } else {
                format!("/{}", escape(field))
            },
            message: "unknown field".to_owned(),
        }
    }
}

impl From<DecodeError> for ProtocolError {
    fn from(e: DecodeError) -> Self {
        ProtocolError::at(e.code, e.path, e.message)
    }
}

/// Pass a nested [`DecodeError`] through a generic serde error without losing the
/// `unknown_field` classification.
pub(crate) fn rethrow<E: de::Error>(e: DecodeError) -> E {
    if e.code == ErrorCode::UnknownField {
        E::unknown_field(&e.path, POINTER)
    } else {
        E::custom(e)
    }
}

pub(crate) fn decode_value<T: DeserializeOwned>(value: Value) -> Result<T, DecodeError> {
    T::deserialize(ValueDe(value))
}

struct ValueDe(Value);

impl<'de> Deserializer<'de> for ValueDe {
    type Error = DecodeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        match self.0 {
            Value::Null => visitor.visit_unit(),
            Value::Bool(v) => visitor.visit_bool(v),
            Value::Number(n) => {
                if let Some(v) = n.as_u64() {
                    visitor.visit_u64(v)
                } else if let Some(v) = n.as_i64() {
                    visitor.visit_i64(v)
                } else {
                    visitor.visit_f64(n.as_f64().unwrap_or(f64::NAN))
                }
            }
            Value::String(v) => visitor.visit_string(v),
            Value::Array(items) => visitor.visit_seq(Items {
                iter: items.into_iter(),
                index: 0,
            }),
            Value::Object(map) => visitor.visit_map(Fields {
                iter: map.into_iter(),
                current: None,
            }),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        match self.0 {
            Value::String(name) => {
                visitor.visit_enum(IntoDeserializer::<DecodeError>::into_deserializer(name))
            }
            _ => Err(DecodeError::invalid(
                "wrong type, expected a string".to_owned(),
            )),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf unit unit_struct seq tuple tuple_struct map struct identifier
        ignored_any
    }
}

struct Items {
    iter: std::vec::IntoIter<Value>,
    index: usize,
}

impl<'de> SeqAccess<'de> for Items {
    type Error = DecodeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, DecodeError> {
        let Some(value) = self.iter.next() else {
            return Ok(None);
        };
        let index = self.index;
        self.index += 1;
        seed.deserialize(ValueDe(value))
            .map(Some)
            .map_err(|e| e.within(&index.to_string()))
    }
}

struct Fields {
    iter: serde_json::map::IntoIter,
    current: Option<(String, Value)>,
}

impl<'de> MapAccess<'de> for Fields {
    type Error = DecodeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, DecodeError> {
        self.current = self.iter.next();
        match &self.current {
            Some((key, _)) => seed
                .deserialize(IntoDeserializer::<DecodeError>::into_deserializer(
                    key.as_str(),
                ))
                .map(Some),
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, DecodeError> {
        let (key, value) = self
            .current
            .take()
            .ok_or_else(|| DecodeError::invalid("value without a key".to_owned()))?;
        seed.deserialize(ValueDe(value)).map_err(|e| e.within(&key))
    }
}

/// Optional field that may be absent but not `null`.
/// Use with `default` and `skip_serializing_if`.
pub(crate) fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

/// Required field that may be `null`. Without this serde reads a missing `Option`
/// as `None`.
pub(crate) fn nullable<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(d)
}

/// List whose items must differ.
pub(crate) fn unique<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Ord,
{
    let items = Vec::<T>::deserialize(d)?;
    let distinct: std::collections::BTreeSet<&T> = items.iter().collect();
    if distinct.len() != items.len() {
        return Err(de::Error::custom("list items must be unique"));
    }
    Ok(items)
}

/// A string with a fixed grammar, checked whenever a value is created.
macro_rules! string_type {
    ($(#[$meta:meta])* $name:ident, $valid:expr, $expected:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, $crate::common::ProtocolError> {
                let value = value.into();
                let valid: fn(&str) -> bool = $valid;
                if valid(&value) {
                    Ok(Self(value))
                } else {
                    Err($crate::common::ProtocolError::new(
                        $crate::common::ErrorCode::SchemaInvalid,
                        concat!("expected ", $expected),
                    ))
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let value = <String as serde::Deserialize>::deserialize(d)?;
                Self::new(value).map_err(|e| serde::de::Error::custom(e.message))
            }
        }
    };
}

/// An integer with inclusive bounds, checked whenever a value is created.
macro_rules! bounded_int {
    ($(#[$meta:meta])* $name:ident, $int:ty, $min:expr, $max:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
        #[serde(transparent)]
        pub struct $name($int);

        impl $name {
            pub const MIN: Self = Self($min);
            pub const MAX: Self = Self($max);

            pub fn new(value: $int) -> Result<Self, $crate::common::ProtocolError> {
                if (Self::MIN.0..=Self::MAX.0).contains(&value) {
                    Ok(Self(value))
                } else {
                    Err($crate::common::ProtocolError::new(
                        $crate::common::ErrorCode::SchemaInvalid,
                        format!("expected an integer from {} to {}", Self::MIN.0, Self::MAX.0),
                    ))
                }
            }

            pub fn get(self) -> $int {
                self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let value = <$int as serde::Deserialize>::deserialize(d)?;
                Self::new(value).map_err(|e| serde::de::Error::custom(e.message))
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_frames_that_are_not_strict_json() {
        for bytes in [
            &br#"{"a":1,"a":2}"#[..],
            br#"{"a":{"b":[{"c":1,"c":1}]}}"#,
            br#"{"a":9007199254740992}"#,
            br#"{"a":-9007199254740992}"#,
            br#"{"a":1} {"b":2}"#,
            br#"{"a":"#,
            b"\xff",
            b"",
        ] {
            let e = parse(bytes).unwrap_err();
            assert_eq!(e.code, ErrorCode::BadFrame, "{bytes:?}");
        }
        assert!(parse(br#"{"a":9007199254740991,"b":-1.5,"c":null}"#).is_ok());
    }

    #[test]
    fn deep_nesting_is_an_error_and_not_a_stack_overflow() {
        let e = parse("[".repeat(200_000).as_bytes()).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadFrame);
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Sample {
        #[serde(default, deserialize_with = "present")]
        optional: Option<u8>,
        #[serde(deserialize_with = "nullable")]
        required: Option<u8>,
    }

    impl Wire for Sample {}

    #[test]
    fn separates_missing_from_null() {
        let ok = Sample::decode(br#"{"required":null}"#).unwrap();
        assert_eq!((ok.optional, ok.required), (None, None));
        for bytes in [
            &br#"{"optional":1}"#[..],
            br#"{"optional":null,"required":1}"#,
        ] {
            let e = Sample::decode(bytes).unwrap_err();
            assert_eq!(e.code, ErrorCode::SchemaInvalid);
        }
    }

    #[test]
    fn unknown_field_path_is_an_escaped_pointer() {
        let e = Sample::decode(br#"{"required":1,"a/b~c":0}"#).unwrap_err();
        assert_eq!(e.code, ErrorCode::UnknownField);
        assert_eq!(e.path(), Some("/a~1b~0c"));
    }
}
