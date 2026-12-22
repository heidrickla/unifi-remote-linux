//! JSON as the protocol allows it: one object, bounded in size and depth, no property twice.

use crate::{Malformed, malformed};
use serde::de::{DeserializeOwned, DeserializeSeed, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

/// The largest message in either direction, on the relay and on a data channel.
pub const MAX_MESSAGE: usize = 64 * 1024;
const MAX_DEPTH: usize = 8;

/// Reads a message into its type.
pub fn parse<T: DeserializeOwned>(text: &str) -> Result<T, Malformed> {
    typed(object(text)?)
}

/// Reads a message as an object of values.
pub fn object(text: &str) -> Result<Map<String, Value>, Malformed> {
    if text.len() > MAX_MESSAGE {
        return Err(malformed(format!("{} bytes", text.len())));
    }
    let mut from = serde_json::Deserializer::from_str(text);
    let value = Strict { depth: 0 }.deserialize(&mut from).map_err(place)?;
    from.end().map_err(place)?;
    match value {
        Value::Object(object) => Ok(object),
        _ => Err(malformed("not an object")),
    }
}

pub(crate) fn typed<T: DeserializeOwned>(object: Map<String, Value>) -> Result<T, Malformed> {
    // serde names the field and the kind of value, and for a wrong string its content: leave that out.
    serde_json::from_value(Value::Object(object)).map_err(|error| {
        let text = error.to_string();
        malformed(text.split(['"', '`']).next().unwrap_or_default().trim())
    })
}

fn place(error: serde_json::Error) -> Malformed {
    malformed(format!("JSON at column {}", error.column()))
}

struct Strict {
    depth: usize,
}

impl Strict {
    fn deeper<E: Error>(&self) -> Result<usize, E> {
        if self.depth == MAX_DEPTH {
            return Err(E::custom("nested too deeply"));
        }
        Ok(self.depth + 1)
    }
}

impl<'de> DeserializeSeed<'de> for Strict {
    type Value = Value;

    fn deserialize<D: serde::Deserializer<'de>>(self, from: D) -> Result<Value, D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Strict {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut from: A) -> Result<Value, A::Error> {
        let depth = self.deeper()?;
        let mut items = Vec::new();
        while let Some(item) = from.next_element_seed(Strict { depth })? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Value, A::Error> {
        let depth = self.deeper()?;
        let mut object = Map::new();
        while let Some(name) = from.next_key::<String>()? {
            let value = from.next_value_seed(Strict { depth })?;
            if object.insert(name, value).is_some() {
                return Err(A::Error::custom("a property twice"));
            }
        }
        Ok(Value::Object(object))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_messages_pass() {
        let object = object(r#"{"a":[1,-2,0.5,null,true,"x"],"b":{"a":1}}"#).unwrap();
        assert_eq!(object["a"][2], 0.5);
        assert_eq!(object["b"]["a"], 1);
    }

    #[test]
    fn a_property_twice_is_refused_at_any_depth() {
        assert!(object(r#"{"a":1,"a":1}"#).is_err());
        assert!(object(r#"{"x":[{"a":1,"a":2}]}"#).is_err());
        // The same name written with an escape is the same name.
        assert!(object(r#"{"a":1,"\u0061":2}"#).is_err());
    }

    #[test]
    fn eight_levels_pass_and_nine_do_not() {
        let nested = |n: usize| format!("{{\"a\":{}{}}}", "[".repeat(n - 1), "]".repeat(n - 1));
        assert!(object(&nested(8)).is_ok());
        assert!(object(&nested(9)).is_err());
        assert!(object(&nested(5000)).is_err());
    }

    #[test]
    fn size_shape_and_trailing_text_are_checked() {
        let sized = |n: usize| format!("{{\"a\":\"{}\"}}", "x".repeat(n - 8));
        assert!(object(&sized(MAX_MESSAGE)).is_ok());
        assert!(object(&sized(MAX_MESSAGE + 1)).is_err());
        for bad in ["", "[]", "1", "{} {}", "{\"a\":1,}", "{\"a\":1e999}"] {
            assert!(object(bad).is_err(), "{bad}");
        }
    }
}
