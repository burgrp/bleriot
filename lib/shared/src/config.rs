//! Identity primitives and constants shared by firmware and host.
//!
//! A device's identity (RF address, XTEA key, channel, spread factor), runtime
//! settings such as its online timeout, and its device-type config are baked into
//! the per-device firmware image by the host `node build` command.

use core::fmt;

/// BleRiot RF address length in bytes.
pub const ADDR_LEN: usize = 4;
/// XTEA shared-key length in bytes.
pub const KEY_LEN: usize = 16;
/// Largest raw RF channel supported by BleRiot.
pub const MAX_RF_CHANNEL: u8 = 83;

/// PAN211x BLE Coded PHY spreading factor: the trade-off between range and on-air time.
///
/// The numeric values match the PAN211x driver, so firmware and host convert
/// with a plain cast. The default is [`SpreadFactor::S8`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum SpreadFactor {
    /// S=8: highest range, about 125 kbps, longest on-air time.
    #[default]
    S8 = 0,
    /// S=2: medium range, about 500 kbps, shorter on-air time.
    S2 = 1,
}

impl SpreadFactor {
    /// Returns the wire value.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Returns the spread factor for a wire value, or `None` for an unknown value.
    pub const fn from_u8(value: u8) -> Option<SpreadFactor> {
        match value {
            0 => Some(SpreadFactor::S8),
            1 => Some(SpreadFactor::S2),
            _ => None,
        }
    }

    /// Returns the symbolic name, `"S8"` or `"S2"`.
    pub const fn name(self) -> &'static str {
        match self {
            SpreadFactor::S8 => "S8",
            SpreadFactor::S2 => "S2",
        }
    }
}

impl fmt::Display for SpreadFactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl TryFrom<u8> for SpreadFactor {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        SpreadFactor::from_u8(value).ok_or(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_factor_names_and_values() {
        assert_eq!(SpreadFactor::default(), SpreadFactor::S8);
        assert_eq!(
            (SpreadFactor::S8.name(), SpreadFactor::S2.name()),
            ("S8", "S2")
        );
        assert_eq!((SpreadFactor::S8.as_u8(), SpreadFactor::S2.as_u8()), (0, 1));
        assert_eq!(SpreadFactor::try_from(1), Ok(SpreadFactor::S2));
        assert_eq!(SpreadFactor::try_from(0xff), Err(0xff));
    }
}
