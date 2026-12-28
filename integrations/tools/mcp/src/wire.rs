//! Reject duplicate keys before selecting a JSON-RPC id or validating a tool.
//! Requests use the narrow tools subset. Responses may contain arbitrary JSON.
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};
use std::fmt;
use toma_core::Error;

pub(super) fn request(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Field<false>>(bytes).map(|field| field.0)
}

pub(super) fn response(bytes: &[u8]) -> toma_core::Result<Value> {
    serde_json::from_slice::<Field<true>>(bytes)
        .map(|field| field.0)
        .map_err(|_| Error::Protocol)
}

struct Field<const RESPONSE: bool>(Value);

impl<'de, const RESPONSE: bool> Deserialize<'de> for Field<RESPONSE> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Fields::<RESPONSE>)
    }
}

struct Fields<const RESPONSE: bool>;

impl<'de, const RESPONSE: bool> Visitor<'de> for Fields<RESPONSE> {
    type Value = Field<RESPONSE>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an unambiguous MCP field")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(de::Error::custom("duplicate MCP field"));
            }
            fields.insert(key, map.next_value::<Field<RESPONSE>>()?.0);
        }
        Ok(Field(Value::Object(fields)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        if !RESPONSE {
            return Err(de::Error::custom("unexpected MCP request array"));
        }
        let mut values = Vec::new();
        while let Some(field) = seq.next_element::<Field<RESPONSE>>()? {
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
        self.response_value(n.into())
    }

    fn visit_f64<E: de::Error>(self, n: f64) -> Result<Self::Value, E> {
        self.response_value(n.into())
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.response_value(Value::Null)
    }
}

impl<const RESPONSE: bool> Fields<RESPONSE> {
    fn response_value<E: de::Error>(self, value: Value) -> Result<Field<RESPONSE>, E> {
        if RESPONSE {
            Ok(Field(value))
        } else {
            Err(E::custom("unexpected MCP request scalar"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_response_support_does_not_widen_requests() {
        for raw in ["null", "[]", "1.5", "-2", r#"{"_meta":{"extra":[]}}"#] {
            assert!(request(raw.as_bytes()).is_err());
            assert!(response(raw.as_bytes()).is_ok());
        }
        let valid = br#"{"_meta":{"extra":true},"id":18446744073709551615}"#;
        assert_eq!(request(valid).unwrap(), response(valid).unwrap());
    }
}
