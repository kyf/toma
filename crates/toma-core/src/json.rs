//! Reject repeated object keys before any conversion into serde_json::Value.
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};
use std::fmt;

/// The restricted subset permits objects, strings, booleans and unsigned integers.
pub fn parse_unique_json<const FULL: bool>(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Field<FULL>>(bytes).map(|field| field.0)
}

struct Field<const FULL: bool>(Value);

impl<'de, const FULL: bool> Deserialize<'de> for Field<FULL> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Fields::<FULL>)
    }
}

struct Fields<const FULL: bool>;

impl<'de, const FULL: bool> Visitor<'de> for Fields<FULL> {
    type Value = Field<FULL>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an unambiguous JSON field")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(de::Error::custom("duplicate JSON field"));
            }
            fields.insert(key, map.next_value::<Field<FULL>>()?.0);
        }
        Ok(Field(Value::Object(fields)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        if !FULL {
            return Err(de::Error::custom("unexpected JSON request array"));
        }
        let mut values = Vec::new();
        while let Some(field) = seq.next_element::<Field<FULL>>()? {
            values.push(field.0);
        }
        Ok(Field(Value::Array(values)))
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
        Ok(Field(Value::String(s.into())))
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<Self::Value, E> {
        Ok(Field(Value::Bool(b)))
    }

    fn visit_u64<E: de::Error>(self, n: u64) -> Result<Self::Value, E> {
        Ok(Field(n.into()))
    }

    fn visit_i64<E: de::Error>(self, n: i64) -> Result<Self::Value, E> {
        self.full_value(n.into())
    }

    fn visit_f64<E: de::Error>(self, n: f64) -> Result<Self::Value, E> {
        self.full_value(n.into())
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.full_value(Value::Null)
    }
}

impl<const FULL: bool> Fields<FULL> {
    fn full_value<E: de::Error>(self, value: Value) -> Result<Field<FULL>, E> {
        if FULL {
            Ok(Field(value))
        } else {
            Err(E::custom("unexpected JSON request scalar"))
        }
    }
}
