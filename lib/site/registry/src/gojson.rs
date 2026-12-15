//! JSON encoding that matches Go's `encoding/json.Marshal` byte for byte for
//! the values this client sends: Go's float format, Go's HTML-safe string
//! escaping, and object keys sorted like Go maps.

use std::io;

use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};
use serde_json::ser::Formatter;

use crate::{Metadata, Value};

/// Encodes `value` like Go's `json.Marshal`.
pub(crate) fn to_vec<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut out,
        GoFormatter,
    ))?;
    Ok(out)
}

/// A [`Value`] serialized with object keys sorted, whatever map order
/// `serde_json` was built with (Go always sorts map keys).
pub(crate) struct Sorted<'a>(pub(crate) &'a Value);

impl Serialize for Sorted<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(map) => SortedMap(map).serialize(serializer),
            Value::Array(items) => serializer.collect_seq(items.iter().map(Sorted)),
            scalar => scalar.serialize(serializer),
        }
    }
}

/// A JSON object serialized with sorted keys.
pub(crate) struct SortedMap<'a>(pub(crate) &'a Metadata);

impl Serialize for SortedMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries: Vec<_> = self.0.iter().collect();
        entries.sort_unstable_by(|left, right| left.0.cmp(right.0));
        let mut map = serializer.serialize_map(Some(entries.len()))?;
        for (key, value) in entries {
            map.serialize_entry(key, &Sorted(value))?;
        }
        map.end()
    }
}

struct GoFormatter;

impl Formatter for GoFormatter {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(format_float(value).as_bytes())
    }

    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        // Go additionally escapes <, >, & and the JavaScript line separators.
        let mut start = 0;
        for (index, ch) in fragment.char_indices() {
            let escaped = match ch {
                '<' => "\\u003c",
                '>' => "\\u003e",
                '&' => "\\u0026",
                '\u{2028}' => "\\u2028",
                '\u{2029}' => "\\u2029",
                _ => continue,
            };
            writer.write_all(&fragment.as_bytes()[start..index])?;
            writer.write_all(escaped.as_bytes())?;
            start = index + ch.len_utf8();
        }
        writer.write_all(&fragment.as_bytes()[start..])
    }
}

/// Formats a finite float like Go's JSON encoder: shortest round-trip digits,
/// plain notation for 1e-6 <= |f| < 1e21, otherwise exponent notation with an
/// explicit sign and no leading zeros in negative exponents.
fn format_float(value: f64) -> String {
    let abs = value.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        let text = format!("{value:e}");
        match text.split_once('e') {
            Some((mantissa, exponent)) if !exponent.starts_with('-') => {
                format!("{mantissa}e+{exponent:0>2}")
            }
            _ => text,
        }
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Expected text of Go's `json.Marshal(float64)`.
    #[test]
    fn floats_match_go() {
        let cases = [
            (0.0, "0"),
            (-0.0, "-0"),
            (3.0, "3"),
            (25.5, "25.5"),
            (0.1, "0.1"),
            (-1.25, "-1.25"),
            (123456789.0, "123456789"),
            (0.000001, "0.000001"),
            (0.0000015, "0.0000015"),
            (0.0000001, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (1e-10, "1e-10"),
            (-2.5e-300, "-2.5e-300"),
            (1e20, "100000000000000000000"),
            (1e21, "1e+21"),
            (1.2345e22, "1.2345e+22"),
            (f64::MAX, "1.7976931348623157e+308"),
            (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
        ];
        for (value, expected) in cases {
            assert_eq!(format_float(value), expected, "{value:?}");
            assert_eq!(to_vec(&json!(value)).unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn strings_are_escaped_like_go() {
        let value = json!("a<b>&c\u{2028}\u{2029}\"\\\n\t\u{1}\u{7f}é");
        // Go output; DEL and non-ASCII stay raw.
        let expected = "\"a\\u003cb\\u003e\\u0026c\\u2028\\u2029\\\"\\\\\\n\\t\\u0001\u{7f}é\"";
        assert_eq!(
            String::from_utf8(to_vec(&value).unwrap()).unwrap(),
            expected
        );
    }

    #[test]
    fn object_keys_are_sorted_recursively() {
        let mut inner = Metadata::new();
        inner.insert("z".into(), json!(1));
        inner.insert("a".into(), json!([{"y": 2, "b": 3}]));
        let value = Value::Object(inner);
        assert_eq!(
            to_vec(&Sorted(&value)).unwrap(),
            br#"{"a":[{"b":3,"y":2}],"z":1}"#
        );
    }
}
