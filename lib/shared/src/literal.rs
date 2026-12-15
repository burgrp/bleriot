//! Rendering of firmware config values as Rust source.
//!
//! `node build` bakes each instance's device config into a generated firmware
//! entry point. Rust has no reflection, so a config type implements
//! [`RustLiteral`]: it returns a Rust expression that constructs an equal value.
//! Implementations exist for primitives, strings, arrays, slices, `Option`,
//! tuples, and `Duration`. [`rust_literal_struct!`](crate::rust_literal_struct)
//! and [`rust_literal_enum!`](crate::rust_literal_enum) implement the trait for
//! plain structs and unit-only enums.
//!
//! Type paths in a literal must resolve in the generated crate. The macros use
//! `module_path!()`, so a type renders with its absolute path, for example
//! `bob_spec::Config { .. }`. The generated crate depends on every workspace
//! package whose crate name starts a path in the literal.

use std::string::{String, ToString};
use std::time::Duration;
use std::vec::Vec;
use std::{format, vec};

/// A value that can render itself as a Rust expression.
pub trait RustLiteral {
    /// Returns a Rust expression that evaluates to an equal value.
    fn rust_literal(&self) -> String;
}

macro_rules! integer_literal {
    ($($ty:ty),*) => {$(
        impl RustLiteral for $ty {
            fn rust_literal(&self) -> String {
                self.to_string()
            }
        }
    )*};
}

integer_literal!(
    u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
);

impl RustLiteral for bool {
    fn rust_literal(&self) -> String {
        self.to_string()
    }
}

macro_rules! float_literal {
    ($($ty:ident),*) => {$(
        impl RustLiteral for $ty {
            fn rust_literal(&self) -> String {
                if self.is_nan() {
                    format!("::core::{}::NAN", stringify!($ty))
                } else if self.is_infinite() && self.is_sign_positive() {
                    format!("::core::{}::INFINITY", stringify!($ty))
                } else if self.is_infinite() {
                    format!("::core::{}::NEG_INFINITY", stringify!($ty))
                } else {
                    // Debug prints the shortest round-trip form with a decimal point or exponent.
                    format!("{:?}", self)
                }
            }
        }
    )*};
}

float_literal!(f32, f64);

impl RustLiteral for char {
    fn rust_literal(&self) -> String {
        format!("{self:?}")
    }
}

impl RustLiteral for str {
    fn rust_literal(&self) -> String {
        format!("{self:?}")
    }
}

impl RustLiteral for String {
    fn rust_literal(&self) -> String {
        self.as_str().rust_literal()
    }
}

impl<T: RustLiteral + ?Sized> RustLiteral for &T {
    fn rust_literal(&self) -> String {
        (**self).rust_literal()
    }
}

impl RustLiteral for () {
    fn rust_literal(&self) -> String {
        "()".into()
    }
}

fn join<T: RustLiteral>(items: &[T]) -> String {
    items
        .iter()
        .map(RustLiteral::rust_literal)
        .collect::<Vec<_>>()
        .join(", ")
}

impl<T: RustLiteral, const N: usize> RustLiteral for [T; N] {
    fn rust_literal(&self) -> String {
        format!("[{}]", join(self))
    }
}

/// A slice renders as a borrowed array, which the generated code promotes to `&'static [T]`.
impl<T: RustLiteral> RustLiteral for [T] {
    fn rust_literal(&self) -> String {
        format!("&[{}]", join(self))
    }
}

/// A vector renders as a borrowed array for a `&'static [T]` firmware field.
impl<T: RustLiteral> RustLiteral for Vec<T> {
    fn rust_literal(&self) -> String {
        self.as_slice().rust_literal()
    }
}

impl<T: RustLiteral> RustLiteral for Option<T> {
    fn rust_literal(&self) -> String {
        match self {
            Some(value) => format!("::core::option::Option::Some({})", value.rust_literal()),
            None => "::core::option::Option::None".into(),
        }
    }
}

impl RustLiteral for Duration {
    fn rust_literal(&self) -> String {
        format!(
            "::core::time::Duration::new({}, {})",
            self.as_secs(),
            self.subsec_nanos()
        )
    }
}

macro_rules! tuple_literal {
    ($($name:ident $index:tt),+) => {
        impl<$($name: RustLiteral),+> RustLiteral for ($($name,)+) {
            fn rust_literal(&self) -> String {
                let parts: Vec<String> = vec![$(self.$index.rust_literal()),+];
                format!("({},)", parts.join(", "))
            }
        }
    };
}

tuple_literal!(A 0);
tuple_literal!(A 0, B 1);
tuple_literal!(A 0, B 1, C 2);
tuple_literal!(A 0, B 1, C 2, D 3);

/// Implements [`RustLiteral`] for a struct with named fields.
///
/// Invoke it in the module that defines the struct and list every field:
///
/// ```
/// pub struct Config {
///     pub period_ms: u32,
///     pub enabled: bool,
/// }
///
/// bleriot_shared::rust_literal_struct!(Config { period_ms, enabled });
/// ```
#[macro_export]
macro_rules! rust_literal_struct {
    ($ty:ident { $($field:ident),* $(,)? }) => {
        impl $crate::literal::RustLiteral for $ty {
            fn rust_literal(&self) -> $crate::__private::String {
                #[allow(unused_mut)]
                let mut fields = $crate::__private::String::new();
                $(
                    fields.push_str(&$crate::__private::format!(
                        " {}: {},",
                        ::core::stringify!($field),
                        $crate::literal::RustLiteral::rust_literal(&self.$field),
                    ));
                )*
                $crate::__private::format!(
                    "{}::{} {{{} }}",
                    ::core::module_path!(),
                    ::core::stringify!($ty),
                    fields,
                )
            }
        }
    };
}

/// Implements [`RustLiteral`] for an enum with unit variants only.
///
/// Invoke it in the module that defines the enum and list every variant:
///
/// ```
/// pub enum Mode {
///     Relay,
///     Thermostat,
/// }
///
/// bleriot_shared::rust_literal_enum!(Mode { Relay, Thermostat });
/// ```
#[macro_export]
macro_rules! rust_literal_enum {
    ($ty:ident { $($variant:ident),+ $(,)? }) => {
        impl $crate::literal::RustLiteral for $ty {
            fn rust_literal(&self) -> $crate::__private::String {
                let variant = match self {
                    $($ty::$variant => ::core::stringify!($variant),)+
                };
                $crate::__private::format!(
                    "{}::{}::{}",
                    ::core::module_path!(),
                    ::core::stringify!($ty),
                    variant,
                )
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum Mode {
        Relay,
        Thermostat,
    }

    crate::rust_literal_enum!(Mode { Relay, Thermostat });

    struct Sensor {
        id: [u8; 2],
    }

    crate::rust_literal_struct!(Sensor { id });

    struct Config {
        period: u32,
        mode: Mode,
        name: &'static str,
        sensors: Vec<Sensor>,
        limit: Option<i16>,
        ratio: f32,
    }

    crate::rust_literal_struct!(Config {
        period,
        mode,
        name,
        sensors,
        limit,
        ratio
    });

    struct Empty {}

    crate::rust_literal_struct!(Empty {});

    #[test]
    fn primitives() {
        assert_eq!(500u32.rust_literal(), "500");
        assert_eq!((-5i8).rust_literal(), "-5");
        assert_eq!(true.rust_literal(), "true");
        assert_eq!(1.0f64.rust_literal(), "1.0");
        assert_eq!(0.1f32.rust_literal(), "0.1");
        assert_eq!(f64::NAN.rust_literal(), "::core::f64::NAN");
        assert_eq!(
            f32::NEG_INFINITY.rust_literal(),
            "::core::f32::NEG_INFINITY"
        );
        assert_eq!('\n'.rust_literal(), "'\\n'");
        assert_eq!("a\"b".rust_literal(), "\"a\\\"b\"");
        assert_eq!([1u8, 2].rust_literal(), "[1, 2]");
        assert_eq!(vec![1u8, 2].rust_literal(), "&[1, 2]");
        assert_eq!(Some(3u8).rust_literal(), "::core::option::Option::Some(3)");
        assert_eq!(
            Duration::from_millis(1500).rust_literal(),
            "::core::time::Duration::new(1, 500000000)"
        );
        assert_eq!((1u8, false).rust_literal(), "(1, false,)");
    }

    #[test]
    fn struct_and_enum_macros() {
        let config = Config {
            period: 500,
            mode: Mode::Thermostat,
            name: "x",
            sensors: vec![Sensor { id: [1, 2] }],
            limit: None,
            ratio: 0.5,
        };
        let _ = Mode::Relay;
        assert_eq!(
            config.rust_literal(),
            "bleriot_shared::literal::tests::Config { period: 500, mode: bleriot_shared::literal::tests::Mode::Thermostat, \
             name: \"x\", sensors: &[bleriot_shared::literal::tests::Sensor { id: [1, 2], }], \
             limit: ::core::option::Option::None, ratio: 0.5, }"
        );
        assert_eq!(
            Empty {}.rust_literal(),
            "bleriot_shared::literal::tests::Empty { }"
        );
    }
}
