//! Hub-side conversions for negative temperature coefficient (NTC) thermistors.
//!
//! Nodes can report an unprocessed ADC sample while the hub does the
//! floating-point sensor calculation. For a low-side thermistor the resistance is
//!
//! ```text
//! Rntc = Rfixed * raw / (ADCMax - raw)
//! ```
//!
//! A high-side thermistor uses the reciprocal divider ratio. Temperature then
//! follows the beta equation, with T and T0 in kelvins:
//!
//! ```text
//! 1/T = 1/T0 + ln(Rntc/R0)/Beta
//! ```

use std::format;

use crate::inventory::{Conversion, Value};

/// The side of the resistive divider that holds the thermistor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    /// `Vref -- fixed resistor -- ADC -- thermistor -- ground`.
    #[default]
    LowSide,
    /// `Vref -- thermistor -- ADC -- fixed resistor -- ground`.
    HighSide,
}

/// An NTC thermistor and its ADC divider.
///
/// Resistances are in ohms, temperatures in degrees Celsius, and `beta` in kelvins.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BetaParams {
    /// ADC code at the reference voltage, for example 4095 for a 12-bit ADC.
    /// Raw codes 0 and `adc_max` are invalid divider endpoints.
    pub adc_max: i32,
    /// Resistance of the fixed divider resistor.
    pub fixed_resistance: f64,
    /// Thermistor resistance at `nominal_temperature_c`.
    pub nominal_resistance: f64,
    /// Temperature at which `nominal_resistance` is specified, commonly 25 °C.
    pub nominal_temperature_c: f64,
    /// Beta coefficient of the thermistor.
    pub beta: f64,
    /// Thermistor position in the divider.
    pub position: Position,
}

/// Returns a read-only conversion from a raw ADC code to degrees Celsius.
///
/// Use it on a register with `read_only` set. The conversion has no encoder
/// because a temperature-to-ADC write is not a sensor action. Decoding rejects
/// raw values at or beyond the divider endpoints because they imply zero or
/// infinite resistance. The divider supply must be the ADC reference.
///
/// # Panics
///
/// Panics when `params` do not describe a physically valid divider. Malformed
/// constants are a device-specification error and fail when the device type is built.
pub fn beta(params: BetaParams) -> Conversion {
    validate(&params);
    let nominal_kelvin = params.nominal_temperature_c + 273.15;
    Conversion::decode_only(move |raw| {
        if raw <= 0 || raw >= params.adc_max {
            return Err(format!(
                "ntc: ADC value {raw} outside valid range 1..{}",
                params.adc_max - 1
            )
            .into());
        }
        let mut ratio = f64::from(raw) / f64::from(params.adc_max - raw);
        if params.position == Position::HighSide {
            ratio = 1.0 / ratio;
        }
        let resistance = params.fixed_resistance * ratio;
        let inverse_kelvin =
            1.0 / nominal_kelvin + (resistance / params.nominal_resistance).ln() / params.beta;
        if inverse_kelvin <= 0.0 || !inverse_kelvin.is_finite() {
            return Err(format!("ntc: ADC value {raw} produces an invalid temperature").into());
        }
        let temperature_c = 1.0 / inverse_kelvin - 273.15;
        if !temperature_c.is_finite() {
            return Err(format!("ntc: ADC value {raw} produces an invalid temperature").into());
        }
        Ok(Value::from(temperature_c))
    })
}

fn validate(params: &BetaParams) {
    assert!(params.adc_max >= 2, "ntc: adc_max must be at least 2");
    require_positive_finite("fixed_resistance", params.fixed_resistance);
    require_positive_finite("nominal_resistance", params.nominal_resistance);
    require_positive_finite("beta", params.beta);
    assert!(
        params.nominal_temperature_c.is_finite() && params.nominal_temperature_c > -273.15,
        "ntc: nominal_temperature_c must be finite and above absolute zero"
    );
}

fn require_positive_finite(name: &str, value: f64) {
    assert!(
        value > 0.0 && value.is_finite(),
        "ntc: {name} must be finite and positive"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::ConversionError;

    fn test_params() -> BetaParams {
        BetaParams {
            adc_max: 1000,
            fixed_resistance: 10_000.0,
            nominal_resistance: 10_000.0,
            nominal_temperature_c: 25.0,
            beta: 3950.0,
            position: Position::LowSide,
        }
    }

    fn decode(conversion: &Conversion, raw: i32) -> Result<f64, ConversionError> {
        (conversion.decode.as_ref().unwrap())(raw).map(|value| value.as_f64().unwrap())
    }

    #[test]
    fn nominal_temperature() {
        for position in [Position::LowSide, Position::HighSide] {
            let conversion = beta(BetaParams {
                position,
                ..test_params()
            });
            let got = decode(&conversion, 500).unwrap();
            assert!((got - 25.0).abs() <= 1e-12, "{position:?}: {got}");
            assert!(
                conversion.encode.is_none(),
                "{position:?}: NTC conversion has an encoder"
            );
        }
    }

    #[test]
    fn known_temperature() {
        let params = BetaParams {
            adc_max: 1_000_000,
            ..test_params()
        };
        let conversion = beta(params);
        // A 10k, beta-3950 thermistor is approximately 697.52 ohms at 100 C.
        let resistance = 697.519_772;
        let raw = (f64::from(params.adc_max) * resistance / (params.fixed_resistance + resistance))
            .round() as i32;
        let got = decode(&conversion, raw).unwrap();
        assert!(
            (got - 100.0).abs() <= 0.01,
            "decode({raw}) = {got:.6} C, want 100 C"
        );
    }

    #[test]
    fn divider_orientation() {
        let low = beta(test_params());
        let high = beta(BetaParams {
            position: Position::HighSide,
            ..test_params()
        });
        let low_value = decode(&low, 250).unwrap();
        let high_value = decode(&high, 750).unwrap();
        assert!(
            (low_value - high_value).abs() <= 1e-12,
            "low {low_value:.9}, high {high_value:.9}"
        );
    }

    #[test]
    fn rejects_divider_endpoints() {
        let conversion = beta(test_params());
        for raw in [-1, 0, 1000, 1001] {
            assert!(decode(&conversion, raw).is_err(), "decode({raw}) succeeded");
        }
    }

    #[test]
    fn rejects_invalid_parameters() {
        type Mutation = (&'static str, fn(&mut BetaParams));
        let cases: [Mutation; 5] = [
            ("ADC maximum", |params| params.adc_max = 1),
            ("fixed resistance", |params| params.fixed_resistance = 0.0),
            ("nominal resistance", |params| {
                params.nominal_resistance = f64::INFINITY
            }),
            ("nominal temperature", |params| {
                params.nominal_temperature_c = -273.15
            }),
            ("beta", |params| params.beta = f64::NAN),
        ];
        for (name, mutate) in cases {
            let mut params = test_params();
            mutate(&mut params);
            assert!(
                std::panic::catch_unwind(|| beta(params)).is_err(),
                "{name}: beta did not panic"
            );
        }
    }
}
