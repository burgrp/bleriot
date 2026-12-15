//! Reusable hub-side register conversions.
//!
//! Nodes still read and write raw `i32` values; these functions run only in the
//! hub's Registry bridge, so they may use floating-point arithmetic freely.

use std::format;

use crate::inventory::{Conversion, ConversionError, Value};

pub mod ntc;

/// Returns a conversion that exposes `raw * factor` through the Registry.
///
/// Encoding applies the inverse operation, rounds to the nearest raw value, and
/// saturates at the `i32` limits.
///
/// # Panics
///
/// Panics if `factor` is zero, NaN, or infinite: such a value cannot define an
/// invertible writable conversion and indicates an invalid device specification.
pub fn scale(factor: f64) -> Conversion {
    linear(factor, 0.0)
}

/// Returns a conversion that exposes `raw * factor + offset` through the Registry.
///
/// Encoding applies the inverse operation, rounds to the nearest raw value, and
/// saturates at the `i32` limits. It accepts any JSON number.
///
/// # Panics
///
/// Panics if `factor` is zero, NaN, or infinite, or if `offset` is NaN or infinite.
pub fn linear(factor: f64, offset: f64) -> Conversion {
    assert!(
        factor != 0.0 && factor.is_finite(),
        "conversion: factor must be finite and non-zero"
    );
    assert!(offset.is_finite(), "conversion: offset must be finite");
    Conversion::new(
        move |raw| {
            let value = f64::from(raw) * factor + offset;
            if !value.is_finite() {
                return Err(
                    format!("conversion: raw value {raw} produces a non-finite value").into(),
                );
            }
            Ok(Value::from(value))
        },
        move |value| {
            let number = numeric_value(value)?;
            Ok(saturate_i32(((number - offset) / factor).round()))
        },
    )
}

/// Returns the finite number held by a Registry value.
pub fn numeric_value(value: &Value) -> Result<f64, ConversionError> {
    let number = match value {
        Value::Number(number) => number.as_f64().ok_or_else(|| {
            ConversionError::from(format!(
                "conversion: expected a numeric value, got {number}"
            ))
        })?,
        other => {
            return Err(format!(
                "conversion: expected a numeric value, got {}",
                json_kind(other)
            )
            .into());
        }
    };
    if !number.is_finite() {
        return Err("conversion: numeric value must be finite".into());
    }
    Ok(number)
}

/// Rounds toward the nearest `i32`, saturating at its limits. NaN maps to zero.
pub fn saturate_i32(value: f64) -> i32 {
    if value >= f64::from(i32::MAX) {
        i32::MAX
    } else if value <= f64::from(i32::MIN) {
        i32::MIN
    } else {
        value as i32
    }
}

/// Returns the JSON kind of a value for error messages.
pub fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::vec;

    fn decode(conversion: &Conversion, raw: i32) -> Result<Value, ConversionError> {
        (conversion.decode.as_ref().unwrap())(raw)
    }

    fn encode(conversion: &Conversion, value: &Value) -> Result<i32, ConversionError> {
        (conversion.encode.as_ref().unwrap())(value)
    }

    #[test]
    fn scale_decodes_and_encodes() {
        let conversion = scale(0.01);
        assert_eq!(decode(&conversion, 1234).unwrap(), json!(12.34));
        let cases = [
            ("float", json!(12.34), 1234),
            ("integer", json!(12), 1200),
            ("unsigned", json!(12u16), 1200),
            ("round down", json!(12.344), 1234),
            ("round up", json!(12.345), 1235),
        ];
        for (name, value, want) in cases {
            assert_eq!(encode(&conversion, &value).unwrap(), want, "{name}");
        }
    }

    #[test]
    fn linear_decodes_and_encodes() {
        let conversion = linear(-0.5, 10.0);
        assert_eq!(decode(&conversion, 8).unwrap(), json!(6.0));
        assert_eq!(encode(&conversion, &json!(6.0)).unwrap(), 8);
    }

    #[test]
    fn linear_round_trip() {
        let conversion = linear(0.125, -40.0);
        for raw in [i32::MIN, -12345, -1, 0, 1, 12345, i32::MAX] {
            let value = decode(&conversion, raw).unwrap();
            assert_eq!(
                encode(&conversion, &value).unwrap(),
                raw,
                "round trip {raw} -> {value}"
            );
        }
    }

    #[test]
    fn linear_saturates() {
        let conversion = scale(1.0);
        assert_eq!(
            encode(&conversion, &json!(f64::from(i32::MAX) * 2.0)).unwrap(),
            i32::MAX
        );
        assert_eq!(
            encode(&conversion, &json!(f64::from(i32::MIN) * 2.0)).unwrap(),
            i32::MIN
        );
    }

    #[test]
    fn linear_rejects_non_numeric_values() {
        let conversion = scale(1.0);
        for value in [
            json!("12"),
            json!(true),
            Value::Null,
            json!([1]),
            json!({"a": 1}),
            Value::from(f64::NAN),
        ] {
            assert!(
                encode(&conversion, &value).is_err(),
                "encode({value}) succeeded"
            );
        }
    }

    #[test]
    fn linear_rejects_non_finite_decoded_value() {
        let conversion = linear(f64::MAX, f64::MAX);
        assert!(decode(&conversion, 2).is_err());
    }

    #[test]
    fn linear_rejects_invalid_parameters() {
        let cases = vec![
            ("zero factor", 0.0, 0.0),
            ("NaN factor", f64::NAN, 0.0),
            ("infinite factor", f64::INFINITY, 0.0),
            ("NaN offset", 1.0, f64::NAN),
            ("infinite offset", 1.0, f64::NEG_INFINITY),
        ];
        for (name, factor, offset) in cases {
            let result = std::panic::catch_unwind(|| linear(factor, offset));
            assert!(result.is_err(), "{name}: linear did not panic");
        }
    }
}
