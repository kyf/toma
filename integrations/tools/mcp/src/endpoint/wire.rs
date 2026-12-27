//! Decode the object/string/u64 subset used by the two request shapes.
//! Do not collapse duplicate keys (including escaped spellings) into a Value.
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, Visitor},
};
use serde_json::{Map, Value};
use std::fmt;

pub(super) fn decode(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Field>(bytes).map(|field| field.0)
}

struct Field(Value);

impl<'de> Deserialize<'de> for Field {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Fields)
    }
}

struct Fields;

impl<'de> Visitor<'de> for Fields {
    type Value = Field;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an MCP request object, string, boolean or unsigned ID")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Field, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(de::Error::custom("duplicate MCP field"));
            }
            fields.insert(key, map.next_value::<Field>()?.0);
        }
        Ok(Field(Value::Object(fields)))
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<Field, E> {
        Ok(Field(Value::String(s.into())))
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<Field, E> {
        Ok(Field(Value::Bool(b)))
    }

    fn visit_u64<E: de::Error>(self, n: u64) -> Result<Field, E> {
        Ok(Field(n.into()))
    }
}
