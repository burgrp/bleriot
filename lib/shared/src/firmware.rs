//! Firmware build and flash policy owned by board crates.
//!
//! A device type carries a [`Manifest`] that names its firmware crate and the
//! typed Cargo and pyOCD settings the host uses to build and flash one node. A
//! [`Chip`] names the MCU tool targets. Deployments only select a board crate
//! and supply per-instance provisioning and configuration.
//!
//! The types hold `&'static str` values so board crates can declare them as
//! constants. Validation turns them into structured tool arguments and never
//! accepts arbitrary command fragments.

use core::fmt;

/// Build and flash targets of one MCU type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Chip {
    /// Chip name used in messages, for example `"py32f030x8"`.
    pub name: &'static str,
    /// Rust target triple of the firmware build, for example `"thumbv6m-none-eabi"`.
    pub rust_target: &'static str,
    /// pyOCD target name used to flash and debug, for example `"py32f030x8"`.
    pub pyocd_target: &'static str,
    /// CMSIS pack that provides the pyOCD target, for example `"PY32F030"`.
    pub cmsis_pack: &'static str,
}

/// pyOCD connection mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConnectMode {
    /// Attach to the running target.
    Attach,
    /// Connect while the target is held in reset.
    UnderReset,
}

impl ConnectMode {
    /// Returns the pyOCD `-M` argument value.
    pub const fn as_str(self) -> &'static str {
        match self {
            ConnectMode::Attach => "attach",
            ConnectMode::UnderReset => "under-reset",
        }
    }
}

/// Cargo `opt-level` of the firmware build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OptLevel {
    /// `opt-level = 0`.
    O0,
    /// `opt-level = 1`.
    O1,
    /// `opt-level = 2`.
    O2,
    /// `opt-level = 3`.
    O3,
    /// `opt-level = "s"`: optimize for size.
    #[default]
    Size,
    /// `opt-level = "z"`: optimize for size, also turn off loop vectorization.
    MinSize,
}

impl OptLevel {
    /// Returns the TOML value of the Cargo profile setting.
    pub const fn toml(self) -> &'static str {
        match self {
            OptLevel::O0 => "0",
            OptLevel::O1 => "1",
            OptLevel::O2 => "2",
            OptLevel::O3 => "3",
            OptLevel::Size => "\"s\"",
            OptLevel::MinSize => "\"z\"",
        }
    }
}

/// Board-owned Cargo policy of the firmware build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CargoProfile {
    /// Features to enable on the firmware crate.
    pub features: &'static [&'static str],
    /// Optimization level of the release build.
    pub opt_level: OptLevel,
}

/// Board-owned probe policy. Zero or `None` values use pyOCD defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PyOcdProfile {
    /// SWD frequency in hertz.
    pub frequency_hz: u32,
    /// Connection mode for `pyocd load`.
    pub load_mode: Option<ConnectMode>,
    /// Connection mode for `pyocd rtt`.
    pub rtt_mode: Option<ConnectMode>,
    /// Connection mode for `pyocd gdb`.
    pub gdb_mode: Option<ConnectMode>,
    /// Stop a running pyOCD process before flashing.
    pub reclaim: bool,
    /// Settling delay after reclaim, in milliseconds.
    pub reclaim_delay_ms: u32,
}

/// Names a firmware crate and its build and flash policy.
///
/// The firmware crate must export `entry` (the runtime entry attribute, for
/// example `cortex_m_rt::entry`) and `run(bleriot_node::Provisioning, Config) -> !`.
/// A firmware without config exports `run(bleriot_node::Provisioning) -> !`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Manifest {
    /// Cargo package name of the firmware crate.
    pub package: &'static str,
    /// Cargo policy.
    pub cargo: CargoProfile,
    /// pyOCD policy.
    pub pyocd: PyOcdProfile,
}

/// Invalid firmware manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// The firmware package name is empty.
    PackageRequired,
    /// The firmware package name is not a valid Cargo package name.
    InvalidPackage(&'static str),
    /// A feature name contains characters Cargo does not accept.
    InvalidFeature(&'static str),
    /// A reclaim delay is set without reclaim.
    ReclaimDelayWithoutReclaim,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::PackageRequired => f.write_str("firmware package is required"),
            ManifestError::InvalidPackage(name) => write!(f, "invalid firmware package {name:?}"),
            ManifestError::InvalidFeature(name) => write!(f, "invalid firmware feature {name:?}"),
            ManifestError::ReclaimDelayWithoutReclaim => {
                f.write_str("pyOCD reclaim delay requires reclaim")
            }
        }
    }
}

impl core::error::Error for ManifestError {}

impl Manifest {
    /// Checks that the manifest translates into structured Cargo and pyOCD arguments.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.package.is_empty() {
            return Err(ManifestError::PackageRequired);
        }
        if !valid_package_name(self.package) {
            return Err(ManifestError::InvalidPackage(self.package));
        }
        for feature in self.cargo.features {
            if !valid_feature_name(feature) {
                return Err(ManifestError::InvalidFeature(feature));
            }
        }
        if !self.pyocd.reclaim && self.pyocd.reclaim_delay_ms != 0 {
            return Err(ManifestError::ReclaimDelayWithoutReclaim);
        }
        Ok(())
    }
}

fn valid_package_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_feature_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.' | '/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_validate() {
        let manifest = Manifest {
            package: "hw-fan-switch",
            cargo: CargoProfile {
                features: &["py32f030x8", "log/rtt"],
                opt_level: OptLevel::MinSize,
            },
            pyocd: PyOcdProfile {
                reclaim: true,
                reclaim_delay_ms: 1000,
                ..PyOcdProfile::default()
            },
        };
        assert_eq!(manifest.validate(), Ok(()));
    }

    #[test]
    fn manifest_validate_rejects_command_fragments() {
        let manifest = Manifest {
            package: "fw;touch",
            ..Manifest::default()
        };
        assert_eq!(
            manifest.validate(),
            Err(ManifestError::InvalidPackage("fw;touch"))
        );
        let manifest = Manifest {
            package: "fw",
            cargo: CargoProfile {
                features: &["a b"],
                ..CargoProfile::default()
            },
            ..Manifest::default()
        };
        assert_eq!(
            manifest.validate(),
            Err(ManifestError::InvalidFeature("a b"))
        );
        assert_eq!(
            Manifest::default().validate(),
            Err(ManifestError::PackageRequired)
        );
    }

    #[test]
    fn manifest_validate_rejects_delay_without_reclaim() {
        let manifest = Manifest {
            package: "fw",
            pyocd: PyOcdProfile {
                reclaim_delay_ms: 1000,
                ..PyOcdProfile::default()
            },
            ..Manifest::default()
        };
        assert_eq!(
            manifest.validate(),
            Err(ManifestError::ReclaimDelayWithoutReclaim)
        );
    }
}
