//! Puya PY32 chip profiles and on-chip memory-map constants.
//!
//! The profiles are plain [`Chip`] values: a device type selects one, and a
//! site can still declare its own chip. Every PY32F0 family is a Cortex-M0+, so
//! all profiles build for `thumbv6m-none-eabi`. The flash and SRAM base
//! addresses are common to every PY32F0 family. The system region (UID, option
//! and factory bytes) differs per family; notably PY32F002B places the UID at the
//! base of the system region instead of `0x1FFF0E00`.

use crate::firmware::Chip;

const THUMBV6M: &str = "thumbv6m-none-eabi";

const fn profile(name: &'static str, cmsis_pack: &'static str) -> Chip {
    Chip {
        name,
        rust_target: THUMBV6M,
        pyocd_target: name,
        cmsis_pack,
    }
}

/// Start of main flash (aliased at 0x0 after boot).
pub const FLASH_BASE: u32 = 0x0800_0000;
/// Start of SRAM.
pub const SRAM_BASE: u32 = 0x2000_0000;

// PY32F002A system region (PY32F002A Datasheet Rev.0.2, §4 "Memory Map",
// Table 4-1). The layout matches PY32F030/PY32F003; only the bootloader is smaller.

/// PY32F002A 128-byte UID region; the first 12 bytes are the UID.
pub const F002A_UID_ADDR: u32 = 0x1FFF_0E00;
/// PY32F002A 128-byte option bytes.
pub const F002A_OPTION_BYTES_BASE: u32 = 0x1FFF_0E80;
/// PY32F002A 128-byte factory config (HSI trim).
pub const F002A_FACTORY_CONFIG_BASE: u32 = 0x1FFF_0F00;
/// PY32F002A 2 KB factory bootloader (system memory).
pub const F002A_BOOTLOADER_BASE: u32 = 0x1FFF_0000;

/// Puya PY32F002Ax5 (20 KB flash / 3 KB RAM).
pub const PY32F002AX5: Chip = profile("py32f002ax5", "PY32F002A");

// PY32F002B system region (PY32F002B Datasheet V1.8, §4 "Memory Map", Table 4-1).

/// PY32F002B 128-byte UID region at the base of the system region; the first 12 bytes are the UID.
pub const F002B_UID_ADDR: u32 = 0x1FFF_0000;
/// PY32F002B 128-byte option bytes.
pub const F002B_OPTION_BYTES_BASE: u32 = 0x1FFF_0080;
/// PY32F002B HSI trim and flash erase/write timing.
pub const F002B_FACTORY_CONFIG0_BASE: u32 = 0x1FFF_0100;
/// PY32F002B trim data and power-on verification code.
pub const F002B_FACTORY_CONFIG1_BASE: u32 = 0x1FFF_0180;
/// PY32F002B 128-byte user OTP memory.
pub const F002B_USER_OTP_BASE: u32 = 0x1FFF_0280;

/// Puya PY32F002Bx5 (24 KB flash / 3 KB RAM).
pub const PY32F002BX5: Chip = profile("py32f002bx5", "PY32F002B");

// PY32F003 system region (PY32F003 Datasheet Rev1.7, §4 "Memory Map", Table 4-1).
// The family shares one die; members differ only in fused-off flash and SRAM.

/// PY32F003 128-byte UID region; the first 12 bytes are the UID.
pub const F003_UID_ADDR: u32 = 0x1FFF_0E00;
/// PY32F003 128-byte option bytes.
pub const F003_OPTION_BYTES_BASE: u32 = 0x1FFF_0E80;
/// PY32F003 128-byte factory config (HSI trim, flash timing).
pub const F003_FACTORY_CONFIG_BASE: u32 = 0x1FFF_0F00;
/// PY32F003 3.5 KB factory bootloader (system memory).
pub const F003_BOOTLOADER_BASE: u32 = 0x1FFF_0000;

/// Puya PY32F003x4 (16 KB flash / 2 KB RAM).
pub const PY32F003X4: Chip = profile("py32f003x4", "PY32F003");
/// Puya PY32F003x6 (32 KB flash / 4 KB RAM).
pub const PY32F003X6: Chip = profile("py32f003x6", "PY32F003");
/// Puya PY32F003x7 (48 KB flash / 6 KB RAM).
pub const PY32F003X7: Chip = profile("py32f003x7", "PY32F003");
/// Puya PY32F003x8 (64 KB flash / 8 KB RAM).
pub const PY32F003X8: Chip = profile("py32f003x8", "PY32F003");

// PY32F030 system region (PY32F030 Datasheet, §4 "Memory Map", Table 4-1).

/// PY32F030 128-byte UID region; the first 12 bytes are the UID.
pub const F030_UID_ADDR: u32 = 0x1FFF_0E00;
/// PY32F030 128-byte option bytes.
pub const F030_OPTION_BYTES_BASE: u32 = 0x1FFF_0E80;
/// PY32F030 128-byte factory config (HSI trim, flash timing).
pub const F030_FACTORY_CONFIG_BASE: u32 = 0x1FFF_0F00;
/// PY32F030 3.5 KB factory bootloader (system memory).
pub const F030_BOOTLOADER_BASE: u32 = 0x1FFF_0000;

/// Puya PY32F030x4 (16 KB flash / 2 KB RAM).
pub const PY32F030X4: Chip = profile("py32f030x4", "PY32F030");
/// Puya PY32F030x6 (32 KB flash / 4 KB RAM).
pub const PY32F030X6: Chip = profile("py32f030x6", "PY32F030");
/// Puya PY32F030x7 (48 KB flash / 6 KB RAM).
pub const PY32F030X7: Chip = profile("py32f030x7", "PY32F030");
/// Puya PY32F030x8 (64 KB flash / 8 KB RAM).
pub const PY32F030X8: Chip = profile("py32f030x8", "PY32F030");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles() {
        let cases = [
            (PY32F002AX5, "py32f002ax5", "PY32F002A"),
            (PY32F002BX5, "py32f002bx5", "PY32F002B"),
            (PY32F003X4, "py32f003x4", "PY32F003"),
            (PY32F003X6, "py32f003x6", "PY32F003"),
            (PY32F003X7, "py32f003x7", "PY32F003"),
            (PY32F003X8, "py32f003x8", "PY32F003"),
            (PY32F030X4, "py32f030x4", "PY32F030"),
            (PY32F030X6, "py32f030x6", "PY32F030"),
            (PY32F030X7, "py32f030x7", "PY32F030"),
            (PY32F030X8, "py32f030x8", "PY32F030"),
        ];
        for (profile, name, pack) in cases {
            let want = Chip {
                name,
                rust_target: "thumbv6m-none-eabi",
                pyocd_target: name,
                cmsis_pack: pack,
            };
            assert_eq!(profile, want);
        }
    }

    #[test]
    fn memory_map_constants() {
        let constants = [
            (FLASH_BASE, 0x0800_0000),
            (SRAM_BASE, 0x2000_0000),
            (F002A_UID_ADDR, 0x1FFF_0E00),
            (F002A_OPTION_BYTES_BASE, 0x1FFF_0E80),
            (F002A_FACTORY_CONFIG_BASE, 0x1FFF_0F00),
            (F002A_BOOTLOADER_BASE, 0x1FFF_0000),
            (F002B_UID_ADDR, 0x1FFF_0000),
            (F002B_OPTION_BYTES_BASE, 0x1FFF_0080),
            (F002B_FACTORY_CONFIG0_BASE, 0x1FFF_0100),
            (F002B_FACTORY_CONFIG1_BASE, 0x1FFF_0180),
            (F002B_USER_OTP_BASE, 0x1FFF_0280),
            (F003_UID_ADDR, 0x1FFF_0E00),
            (F003_OPTION_BYTES_BASE, 0x1FFF_0E80),
            (F003_FACTORY_CONFIG_BASE, 0x1FFF_0F00),
            (F003_BOOTLOADER_BASE, 0x1FFF_0000),
            (F030_UID_ADDR, 0x1FFF_0E00),
            (F030_OPTION_BYTES_BASE, 0x1FFF_0E80),
            (F030_FACTORY_CONFIG_BASE, 0x1FFF_0F00),
            (F030_BOOTLOADER_BASE, 0x1FFF_0000),
        ];
        for (got, want) in constants {
            assert_eq!(got, want);
        }
    }
}
