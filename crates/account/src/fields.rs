//! Reading a credential the way the specification asks: every field may be missing, unknown ones
//! are ignored, and a broken list entry goes without taking the list with it.
//!
//! The servers write the same value as a number in one answer and as text in another, and the
//! vendor's apps read both. So does every simple form here.

use crate::secret::Secret;
use serde_json::Value;

pub(crate) trait Field: Sized {
    /// `None` when the value has another form than expected.
    fn parse(value: &Value) -> Option<Self>;

    /// The same for an entry of a list, which has to be whole.
    fn parse_entry(value: &Value) -> Option<Self> {
        Self::parse(value)
    }
}

impl Field for String {
    /// Numbers count as text: ids and versions come in both forms.
    fn parse(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }
}

impl Field for Secret {
    fn parse(value: &Value) -> Option<Self> {
        String::parse(value).map(Self::new)
    }
}

impl Field for bool {
    fn parse(value: &Value) -> Option<Self> {
        match value {
            Value::Bool(yes) => Some(*yes),
            Value::Number(number) => number.as_i64().map(|number| number != 0),
            Value::String(text) if text.eq_ignore_ascii_case("true") => Some(true),
            Value::String(text) if text.eq_ignore_ascii_case("false") => Some(false),
            _ => None,
        }
    }
}

impl Field for i64 {
    fn parse(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) => text.trim().parse().ok(),
            other => other.as_i64(),
        }
    }
}

impl Field for Value {
    fn parse(value: &Value) -> Option<Self> {
        Some(value.clone())
    }
}

impl<T: Field> Field for Option<T> {
    fn parse(value: &Value) -> Option<Self> {
        T::parse(value).map(Some)
    }
}

impl<T: Field> Field for Vec<T> {
    fn parse(value: &Value) -> Option<Self> {
        let entries = value.as_array()?;
        Some(entries.iter().filter_map(T::parse_entry).collect())
    }
}

/// Entries that come as a list, as an object with `list`, or as one entry by itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Entries<T>(pub Vec<T>);

impl<T> Default for Entries<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Field> Field for Entries<T> {
    fn parse(value: &Value) -> Option<Self> {
        let list = match value {
            Value::Object(object) => match object.get("list") {
                Some(list) => list,
                None => return Some(Self(T::parse_entry(value).into_iter().collect())),
            },
            other => other,
        };
        Vec::parse(list).map(Self)
    }
}

/// Defines a record and how it is read. A field's JSON name is its own unless given.
macro_rules! record {
    ($($(#[$meta:meta])* $name:ident { $($(#[$note:meta])* $field:ident: $type:ty $(= $key:literal)?,)* })*) => {$(
        $(#[$meta])*
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct $name { $($(#[$note])* pub $field: $type,)* }

        impl $name {
            /// The record, and whether every field that was there had the right form.
            fn read(value: &serde_json::Value) -> Option<(Self, bool)> {
                let object = value.as_object()?;
                let mut whole = true;
                let record = Self {
                    $($field: {
                        let key = record!(@key $field $($key)?);
                        match object.get(key) {
                            None | Some(serde_json::Value::Null) => Default::default(),
                            Some(value) => crate::fields::Field::parse(value).unwrap_or_else(|| {
                                whole = false;
                                Default::default()
                            }),
                        }
                    },)*
                };
                Some((record, whole))
            }
        }

        impl crate::fields::Field for $name {
            fn parse(value: &serde_json::Value) -> Option<Self> {
                Self::read(value).map(|(record, _)| record)
            }

            fn parse_entry(value: &serde_json::Value) -> Option<Self> {
                Self::read(value).and_then(|(record, whole)| whole.then_some(record))
            }
        }
    )*};
    (@key $field:ident) => { stringify!($field) };
    (@key $field:ident $key:literal) => { $key };
}
pub(crate) use record;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_and_text_are_the_same_value() {
        for value in [json!(1700000000), json!("1700000000")] {
            assert_eq!(i64::parse(&value), Some(1_700_000_000), "{value}");
            assert_eq!(String::parse(&value).as_deref(), Some("1700000000"));
            assert_eq!(Secret::parse(&value).unwrap().expose(), "1700000000");
        }
        for (value, expected) in [
            (json!(true), Some(true)),
            (json!("True"), Some(true)),
            (json!(1), Some(true)),
            (json!("false"), Some(false)),
            (json!(0), Some(false)),
            (json!("perhaps"), None),
            (json!([true]), None),
        ] {
            assert_eq!(bool::parse(&value), expected, "{value}");
        }
        assert_eq!(i64::parse(&json!("soon")), None);
        assert_eq!(Secret::parse(&json!({"a": 1})), None);
    }
}
