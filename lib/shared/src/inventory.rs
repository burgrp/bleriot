//! The type-safe, code-as-configuration model of a BleRiot deployment.
//!
//! A site crate declares an [`Inventory`] (a list of [`Instance`]s) in Rust and
//! passes it to the host runtime; there is no JSON or external configuration.
//!
//! An instance binds one physical device to its identity (RF address, XTEA key,
//! RF channel), its device type (a shared [`DeviceType`] with the register
//! table), optional per-device firmware settings such as its online timeout,
//! optional deployment-specific Registry names, and its device-type-specific
//! [`Config`], which `node build` bakes into the firmware image.
//!
//! A register's wire identity is its stable, hand-assigned [`Register::tag`],
//! not its position. Tags are unique and nonzero within a device type and are
//! never reused once retired.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::string::String;
use std::sync::Arc;
use std::time::Duration;
use std::vec::Vec;
use std::{format, vec};

use crate::config::{ADDR_LEN, KEY_LEN, MAX_RF_CHANNEL, SpreadFactor};
pub use crate::firmware::{Chip, Manifest};
use crate::literal::RustLiteral;

/// A value exchanged with the Registry.
pub type Value = serde_json::Value;

/// Error returned by a register conversion.
pub type ConversionError = std::boxed::Box<dyn std::error::Error + Send + Sync>;

/// Converts a raw node value into a Registry value.
pub type DecodeFn = Arc<dyn Fn(i32) -> Result<Value, ConversionError> + Send + Sync>;

/// Converts a Registry change request into a raw node value.
pub type EncodeFn = Arc<dyn Fn(&Value) -> Result<i32, ConversionError> + Send + Sync>;

/// Hub-side interpretation of a register's `i32` wire value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RegType {
    /// Integer.
    #[default]
    Int,
    /// Floating point.
    Float,
    /// Boolean: nonzero is true.
    Bool,
}

impl RegType {
    /// Returns the Registry metadata name: `"int"`, `"float"`, or `"bool"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            RegType::Int => "int",
            RegType::Float => "float",
            RegType::Bool => "bool",
        }
    }
}

impl fmt::Display for RegType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Translates between the raw `i32` on the wire and the value exposed through the Registry.
///
/// `decode` runs for values received from a node; `encode` runs for consumer
/// writes sent to a node. The default value selects the natural conversion for
/// [`Register::typ`]. A custom conversion on a writable register must define
/// both functions. A read-only register may define `decode` alone and must
/// leave `encode` unset.
#[derive(Clone, Default)]
pub struct Conversion {
    /// Raw node value to Registry value.
    pub decode: Option<DecodeFn>,
    /// Registry request to raw node value.
    pub encode: Option<EncodeFn>,
}

impl Conversion {
    /// Creates a two-way conversion.
    pub fn new(
        decode: impl Fn(i32) -> Result<Value, ConversionError> + Send + Sync + 'static,
        encode: impl Fn(&Value) -> Result<i32, ConversionError> + Send + Sync + 'static,
    ) -> Conversion {
        Conversion {
            decode: Some(Arc::new(decode)),
            encode: Some(Arc::new(encode)),
        }
    }

    /// Creates a decode-only conversion for a read-only register.
    pub fn decode_only(
        decode: impl Fn(i32) -> Result<Value, ConversionError> + Send + Sync + 'static,
    ) -> Conversion {
        Conversion {
            decode: Some(Arc::new(decode)),
            encode: None,
        }
    }

    /// Reports whether neither function is set.
    pub fn is_default(&self) -> bool {
        self.decode.is_none() && self.encode.is_none()
    }
}

impl fmt::Debug for Conversion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Conversion")
            .field("decode", &self.decode.is_some())
            .field("encode", &self.encode.is_some())
            .finish()
    }
}

/// Maps permanent register tags to complete deployment-specific Registry names.
///
/// Omitted tags keep the default `"<instance>.<register>"` name.
pub type RegistryNames = BTreeMap<u16, String>;

/// One register of a device type.
#[derive(Clone, Debug, Default)]
pub struct Register {
    /// Permanent wire identity: unique and nonzero within the device type, never
    /// reused once retired. The wire carries it as the `u16` REG field.
    pub tag: u16,
    /// Driver-facing register name (for example `"setpoint"`). It supplies the
    /// default Registry name and does not change with per-instance remapping.
    pub name: String,
    /// Interpretation of the `i32` wire value.
    pub typ: RegType,
    /// Ignore all Registry consumer writes when true.
    pub read_only: bool,
    /// Optional custom conversion; the default selects the conversion for `typ`.
    pub conversion: Conversion,
    /// Descriptive data merged into the Registry metadata.
    pub metadata: BTreeMap<String, String>,
}

/// A reusable register table of one class of device (for example `"bob"`).
#[derive(Clone, Debug, Default)]
pub struct DeviceType {
    /// Stable, human-readable type name.
    pub name: String,
    /// Register table. Order is irrelevant to the wire.
    pub registers: Vec<Register>,
    /// MCU tool targets for building and flashing. The hub ignores it.
    pub chip: Chip,
    /// Firmware crate and its board-owned build and flash policy, if any.
    pub firmware: Option<Manifest>,
}

/// An RF channel and the spreading factor that every node on it uses.
///
/// Declare each channel once and share the value across instances; validation
/// rejects inconsistent assignments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Channel {
    /// Required, unique name (for example `"far"`). It scopes the per-channel
    /// diagnostic registers.
    pub name: String,
    /// Raw RF channel number: 0..83 selects 2400..2483 MHz.
    pub number: u8,
    /// BLE Coded PHY spreading factor of the channel. The default is S8.
    pub spread_factor: SpreadFactor,
}

impl Channel {
    /// Creates a channel.
    pub fn new(name: impl Into<String>, number: u8, spread_factor: SpreadFactor) -> Channel {
        Channel {
            name: name.into(),
            number,
            spread_factor,
        }
    }
}

/// Device-type-specific configuration baked into a node's firmware image.
///
/// It holds any value that renders itself as a Rust expression; see
/// [`RustLiteral`]. The default holds no config.
#[derive(Clone, Default)]
pub struct Config(Option<Arc<dyn RustLiteral + Send + Sync>>);

impl Config {
    /// Holds no config: the firmware `run` function takes only provisioning.
    pub const fn none() -> Config {
        Config(None)
    }

    /// Wraps a config value.
    pub fn new<T: RustLiteral + Send + Sync + 'static>(value: T) -> Config {
        Config(Some(Arc::new(value)))
    }

    /// Reports whether no config is set.
    pub fn is_none(&self) -> bool {
        self.0.is_none()
    }

    /// Returns the Rust expression of the config, if set.
    pub fn rust_literal(&self) -> Option<String> {
        self.0.as_ref().map(|value| value.rust_literal())
    }
}

impl<T: RustLiteral + Send + Sync + 'static> From<T> for Config {
    fn from(value: T) -> Config {
        Config::new(value)
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.rust_literal() {
            Some(literal) => write!(f, "Config({literal})"),
            None => f.write_str("Config(None)"),
        }
    }
}

/// One physical device of the deployment.
#[derive(Clone, Debug, Default)]
pub struct Instance {
    /// Unique device name; it scopes the default Registry names (for example `"kitchen"`).
    pub name: String,
    /// Excludes the device from the hub, not from validation or node tooling.
    pub disabled: bool,
    /// Random, nonzero RF address, generated by `node new` and baked into the firmware.
    pub address: [u8; ADDR_LEN],
    /// XTEA shared key.
    pub key: [u8; KEY_LEN],
    /// RF channel and the spreading factor shared with every node on it.
    pub channel: Channel,
    /// Device type (register table).
    pub device_type: DeviceType,
    /// How long the firmware reports online after a valid packet. Zero uses the
    /// firmware default of 10 seconds.
    pub online_timeout: Duration,
    /// Optional complete Registry names for selected register tags.
    pub registry_names: RegistryNames,
    /// Device-type-specific configuration baked into the firmware image.
    pub config: Config,
}

impl Instance {
    /// Returns the complete Registry name of `register`: an explicit mapping
    /// wins, otherwise `"<instance>.<register>"`.
    pub fn registry_name(&self, register: &Register) -> String {
        match self.registry_names.get(&register.tag) {
            Some(name) => name.clone(),
            None => format!("{}.{}", self.name, register.name),
        }
    }
}

/// Inventory or device-type validation failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationError(String);

impl ValidationError {
    fn new(message: impl Into<String>) -> ValidationError {
        ValidationError(message.into())
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ValidationError {}

impl DeviceType {
    /// Checks the register table: tags nonzero and unique, names non-empty and
    /// unique, and custom conversions consistent with the access mode.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.name.is_empty() {
            return Err(ValidationError::new("device type: name is required"));
        }
        if let Some(manifest) = &self.firmware {
            manifest.validate().map_err(|err| {
                ValidationError::new(format!("device type {:?}: {err}", self.name))
            })?;
        }
        let mut tags = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for register in &self.registers {
            if register.tag == 0 {
                return Err(ValidationError::new(format!(
                    "device type {:?}: register {:?} has reserved tag 0",
                    self.name, register.name
                )));
            }
            if !tags.insert(register.tag) {
                return Err(ValidationError::new(format!(
                    "device type {:?}: duplicate register tag {}",
                    self.name, register.tag
                )));
            }
            if register.name.is_empty() {
                return Err(ValidationError::new(format!(
                    "device type {:?}: register with tag {} has no name",
                    self.name, register.tag
                )));
            }
            if !names.insert(register.name.as_str()) {
                return Err(ValidationError::new(format!(
                    "device type {:?}: duplicate register name {:?}",
                    self.name, register.name
                )));
            }
            let conversion = &register.conversion;
            if register.read_only {
                if conversion.encode.is_some() {
                    return Err(ValidationError::new(format!(
                        "device type {:?}: read-only register {:?} must not define Conversion.encode",
                        self.name, register.name
                    )));
                }
            } else if conversion.decode.is_some() != conversion.encode.is_some() {
                return Err(ValidationError::new(format!(
                    "device type {:?}: writable register {:?} must define both Conversion.decode and Conversion.encode",
                    self.name, register.name
                )));
            }
        }
        Ok(())
    }
}

/// The full set of devices of a deployment.
#[derive(Clone, Debug, Default)]
pub struct Inventory(pub Vec<Instance>);

impl Deref for Inventory {
    type Target = Vec<Instance>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Inventory {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<Vec<Instance>> for Inventory {
    fn from(instances: Vec<Instance>) -> Inventory {
        Inventory(instances)
    }
}

impl FromIterator<Instance> for Inventory {
    fn from_iter<I: IntoIterator<Item = Instance>>(iter: I) -> Inventory {
        Inventory(iter.into_iter().collect())
    }
}

impl IntoIterator for Inventory {
    type Item = Instance;
    type IntoIter = vec::IntoIter<Instance>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a Inventory {
    type Item = &'a Instance;
    type IntoIter = std::slice::Iter<'a, Instance>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl Inventory {
    /// Returns a new inventory of the instances that take part in the hub, in order.
    pub fn enabled(&self) -> Inventory {
        self.iter()
            .filter(|instance| !instance.disabled)
            .cloned()
            .collect()
    }

    /// Checks the whole inventory, including disabled instances.
    ///
    /// Every device type is valid; instance names, nonzero addresses, and
    /// resolved Registry names are unique; Registry name mappings refer to
    /// existing tags and non-empty names; channel numbers are in 0..83; spread
    /// factors are uniform per channel; and channel names and numbers form a
    /// one-to-one mapping.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let mut names = std::collections::HashSet::new();
        let mut addresses: HashMap<[u8; ADDR_LEN], &str> = HashMap::new();
        let mut registry_owners: HashMap<String, (&str, &str)> = HashMap::new();
        for (index, instance) in self.iter().enumerate() {
            if instance.name.is_empty() {
                return Err(ValidationError::new(format!(
                    "instance {index}: name is required"
                )));
            }
            if !names.insert(instance.name.as_str()) {
                return Err(ValidationError::new(format!(
                    "duplicate instance name {:?}",
                    instance.name
                )));
            }
            if instance.address == [0; ADDR_LEN] {
                return Err(ValidationError::new(format!(
                    "instance {:?}: address 0 is reserved",
                    instance.name
                )));
            }
            if let Some(owner) = addresses.insert(instance.address, &instance.name) {
                return Err(ValidationError::new(format!(
                    "instances {:?} and {:?} have duplicate address {}",
                    owner,
                    instance.name,
                    hex_upper(&instance.address)
                )));
            }
            instance.device_type.validate().map_err(|err| {
                ValidationError::new(format!("instance {:?}: {err}", instance.name))
            })?;
            for (tag, name) in &instance.registry_names {
                if !instance
                    .device_type
                    .registers
                    .iter()
                    .any(|register| register.tag == *tag)
                {
                    return Err(ValidationError::new(format!(
                        "instance {:?}: RegistryNames contains unknown register tag {tag}",
                        instance.name
                    )));
                }
                if name.is_empty() {
                    return Err(ValidationError::new(format!(
                        "instance {:?}: RegistryNames tag {tag} has an empty Registry name",
                        instance.name
                    )));
                }
            }
            for register in &instance.device_type.registers {
                let name = instance.registry_name(register);
                if let Some((owner, owner_register)) = registry_owners.get(&name) {
                    return Err(ValidationError::new(format!(
                        "Registry name {name:?} is used by instance {owner:?} register {owner_register:?} and instance {:?} register {:?}",
                        instance.name, register.name
                    )));
                }
                registry_owners.insert(name, (&instance.name, &register.name));
            }
        }
        self.validate_channels()?;
        self.spread_factor_by_channel()?;
        Ok(())
    }

    // Channel names scope per-channel diagnostic registers, so names and numbers
    // must form a one-to-one mapping.
    fn validate_channels(&self) -> Result<(), ValidationError> {
        let mut name_by_number: HashMap<u8, &str> = HashMap::new();
        let mut number_by_name: HashMap<&str, u8> = HashMap::new();
        for instance in self.iter() {
            let channel = &instance.channel;
            if channel.number > MAX_RF_CHANNEL {
                return Err(ValidationError::new(format!(
                    "instance {:?}: RF channel {} is outside 0..83",
                    instance.name, channel.number
                )));
            }
            if channel.name.is_empty() {
                return Err(ValidationError::new(format!(
                    "instance {:?}: channel {} has no name",
                    instance.name, channel.number
                )));
            }
            if let Some(previous) = name_by_number.get(&channel.number)
                && *previous != channel.name
            {
                return Err(ValidationError::new(format!(
                    "channel {} has two names {:?} and {:?}",
                    channel.number, previous, channel.name
                )));
            }
            if let Some(previous) = number_by_name.get(channel.name.as_str())
                && *previous != channel.number
            {
                return Err(ValidationError::new(format!(
                    "channel name {:?} used for two numbers {} and {}",
                    channel.name, previous, channel.number
                )));
            }
            name_by_number.insert(channel.number, &channel.name);
            number_by_name.insert(&channel.name, channel.number);
        }
        Ok(())
    }

    /// Maps each RF channel number to its name. Call [`Inventory::validate`]
    /// first to make sure the mapping is one-to-one.
    pub fn channel_names(&self) -> BTreeMap<u8, String> {
        self.iter()
            .map(|instance| (instance.channel.number, instance.channel.name.clone()))
            .collect()
    }

    /// Maps each RF channel number to the spreading factor of its nodes.
    ///
    /// The hub drives one spreading factor per channel and dongle, so two nodes
    /// on one channel that disagree are an error.
    pub fn spread_factor_by_channel(&self) -> Result<BTreeMap<u8, SpreadFactor>, ValidationError> {
        let mut by_channel: BTreeMap<u8, (SpreadFactor, &str)> = BTreeMap::new();
        for instance in self.iter() {
            let channel = &instance.channel;
            if let Some((previous, owner)) = by_channel.get(&channel.number)
                && *previous != channel.spread_factor
            {
                return Err(ValidationError::new(format!(
                    "channel {}: instance {:?} uses spreading factor {} but {:?} uses {}; a channel must use one spreading factor",
                    channel.number, instance.name, channel.spread_factor, owner, previous
                )));
            }
            by_channel.insert(channel.number, (channel.spread_factor, &instance.name));
        }
        Ok(by_channel
            .into_iter()
            .map(|(number, (sf, _))| (number, sf))
            .collect())
    }
}

fn hex_upper(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware::Manifest;
    use std::string::ToString;

    fn bob_type() -> DeviceType {
        DeviceType {
            name: "bob".into(),
            registers: vec![
                Register {
                    tag: 1,
                    name: "green".into(),
                    ..Register::default()
                },
                Register {
                    tag: 2,
                    name: "red".into(),
                    ..Register::default()
                },
                Register {
                    tag: 3,
                    name: "gpio".into(),
                    ..Register::default()
                },
            ],
            ..DeviceType::default()
        }
    }

    fn instance(name: &str, address: u8, channel: Channel) -> Instance {
        let mut addr = [0; ADDR_LEN];
        addr[0] = address;
        Instance {
            name: name.into(),
            address: addr,
            channel,
            device_type: bob_type(),
            ..Instance::default()
        }
    }

    fn far() -> Channel {
        Channel::new("far", 37, SpreadFactor::S8)
    }

    fn near() -> Channel {
        Channel::new("near", 11, SpreadFactor::S8)
    }

    fn register(tag: u16, name: &str) -> Register {
        Register {
            tag,
            name: name.into(),
            typ: RegType::Bool,
            ..Register::default()
        }
    }

    fn assert_error_contains(result: Result<(), ValidationError>, needle: &str) {
        match result {
            Err(err) => assert!(
                err.to_string().contains(needle),
                "error {err:?} lacks {needle:?}"
            ),
            Ok(()) => panic!("expected an error containing {needle:?}"),
        }
    }

    #[test]
    fn device_type_validate_ok() {
        assert_eq!(bob_type().validate(), Ok(()));
        let read_only = DeviceType {
            name: "sensor".into(),
            registers: vec![Register {
                tag: 1,
                name: "temperature".into(),
                typ: RegType::Float,
                read_only: true,
                conversion: Conversion::decode_only(|raw| Ok(Value::from(f64::from(raw) / 100.0))),
                ..Register::default()
            }],
            ..DeviceType::default()
        };
        assert_eq!(read_only.validate(), Ok(()));
    }

    #[test]
    fn device_type_validate_errors() {
        let incomplete = Register {
            typ: RegType::Float,
            conversion: Conversion {
                decode: Some(Arc::new(|raw| Ok(Value::from(raw)))),
                encode: None,
            },
            ..register(1, "a")
        };
        let encoder_on_read_only = Register {
            typ: RegType::Float,
            read_only: true,
            conversion: Conversion {
                decode: None,
                encode: Some(Arc::new(|_| Ok(0))),
            },
            ..register(1, "a")
        };
        let cases = [
            (
                "no name",
                DeviceType {
                    registers: vec![register(1, "a")],
                    ..DeviceType::default()
                },
            ),
            (
                "invalid firmware",
                DeviceType {
                    name: "t".into(),
                    firmware: Some(Manifest {
                        package: "invalid package",
                        ..Manifest::default()
                    }),
                    ..DeviceType::default()
                },
            ),
            (
                "zero tag",
                DeviceType {
                    name: "t".into(),
                    registers: vec![register(0, "a")],
                    ..DeviceType::default()
                },
            ),
            (
                "dup tag",
                DeviceType {
                    name: "t".into(),
                    registers: vec![register(1, "a"), register(1, "b")],
                    ..DeviceType::default()
                },
            ),
            (
                "empty reg name",
                DeviceType {
                    name: "t".into(),
                    registers: vec![register(1, "")],
                    ..DeviceType::default()
                },
            ),
            (
                "dup reg name",
                DeviceType {
                    name: "t".into(),
                    registers: vec![register(1, "a"), register(2, "a")],
                    ..DeviceType::default()
                },
            ),
            (
                "incomplete writable conversion",
                DeviceType {
                    name: "t".into(),
                    registers: vec![incomplete],
                    ..DeviceType::default()
                },
            ),
            (
                "encoder on read-only register",
                DeviceType {
                    name: "t".into(),
                    registers: vec![encoder_on_read_only],
                    ..DeviceType::default()
                },
            ),
        ];
        for (name, device_type) in cases {
            assert!(device_type.validate().is_err(), "expected error for {name}");
        }
    }

    #[test]
    fn inventory_validate_ok() {
        let mut kitchen = instance("kitchen", 1, far());
        kitchen
            .registry_names
            .insert(1, "zones.kitchen.light.green".into());
        let inventory = Inventory(vec![kitchen, instance("living", 2, near())]);
        assert_eq!(inventory.validate(), Ok(()));
    }

    #[test]
    fn inventory_enabled() {
        let named = |name: &str, disabled: bool| Instance {
            name: name.into(),
            disabled,
            ..Instance::default()
        };
        let cases: [(&str, Vec<Instance>, Vec<&str>); 5] = [
            ("empty", vec![], vec![]),
            (
                "default enabled",
                vec![named("first", false)],
                vec!["first"],
            ),
            ("all disabled", vec![named("first", true)], vec![]),
            (
                "mixed",
                vec![
                    named("first", true),
                    named("second", false),
                    named("third", true),
                    named("fourth", false),
                    named("fifth", true),
                ],
                vec!["second", "fourth"],
            ),
            (
                "single disabled among enabled",
                vec![named("a", false), named("b", true)],
                vec!["a"],
            ),
        ];
        for (name, instances, want) in cases {
            let inventory = Inventory(instances);
            let original: Vec<(String, bool)> = inventory
                .iter()
                .map(|instance| (instance.name.clone(), instance.disabled))
                .collect();
            let mut enabled = inventory.enabled();
            assert!(enabled.iter().all(|instance| !instance.disabled), "{name}");
            let names: Vec<&str> = enabled
                .iter()
                .map(|instance| instance.name.as_str())
                .collect();
            assert_eq!(names, want, "{name}");
            if let Some(first) = enabled.first_mut() {
                first.name = "changed".into();
            }
            let after: Vec<(String, bool)> = inventory
                .iter()
                .map(|instance| (instance.name.clone(), instance.disabled))
                .collect();
            assert_eq!(
                after, original,
                "{name}: enabled modified the original inventory"
            );
        }
    }

    #[test]
    fn inventory_validate_disabled_instance() {
        let mut kitchen = instance("kitchen", 1, far());
        kitchen.disabled = true;
        let mut inventory = Inventory(vec![kitchen]);
        assert_eq!(inventory.validate(), Ok(()));
        inventory[0].address = [0; ADDR_LEN];
        assert!(
            inventory.validate().is_err(),
            "disabled instance bypassed validation"
        );
    }

    #[test]
    fn instance_registry_name() {
        let mut kitchen = Instance {
            name: "kitchen".into(),
            ..Instance::default()
        };
        kitchen
            .registry_names
            .insert(1, "zones.kitchen.light.green".into());
        assert_eq!(
            kitchen.registry_name(&register(1, "green")),
            "zones.kitchen.light.green"
        );
        assert_eq!(kitchen.registry_name(&register(2, "red")), "kitchen.red");
    }

    #[test]
    fn inventory_validate_errors() {
        let empty_name = Inventory(vec![Instance {
            channel: far(),
            device_type: bob_type(),
            ..Instance::default()
        }]);
        assert_error_contains(empty_name.validate(), "name is required");

        let duplicate_name = Inventory(vec![
            instance("kitchen", 1, far()),
            instance("kitchen", 2, far()),
        ]);
        assert_error_contains(duplicate_name.validate(), "duplicate instance name");

        let zero_address = Inventory(vec![instance("kitchen", 0, far())]);
        assert_error_contains(zero_address.validate(), "address 0 is reserved");

        let duplicate_address = Inventory(vec![
            instance("kitchen", 1, far()),
            instance("living", 1, far()),
        ]);
        assert_error_contains(duplicate_address.validate(), "duplicate address 01000000");

        let mut bad_type = instance("kitchen", 1, far());
        bad_type.device_type = DeviceType {
            name: "t".into(),
            registers: vec![register(0, "a")],
            ..DeviceType::default()
        };
        assert_error_contains(Inventory(vec![bad_type]).validate(), "reserved tag 0");

        let mut unknown_tag = instance("kitchen", 1, far());
        unknown_tag
            .registry_names
            .insert(99, "zones.kitchen.unknown".into());
        assert_error_contains(
            Inventory(vec![unknown_tag]).validate(),
            "unknown register tag 99",
        );

        let mut empty_mapping = instance("kitchen", 1, far());
        empty_mapping.registry_names.insert(1, String::new());
        assert_error_contains(
            Inventory(vec![empty_mapping]).validate(),
            "empty Registry name",
        );

        let mut duplicate_mapping = instance("kitchen", 1, far());
        duplicate_mapping
            .registry_names
            .insert(1, "zones.kitchen.light".into());
        duplicate_mapping
            .registry_names
            .insert(2, "zones.kitchen.light".into());
        assert_error_contains(
            Inventory(vec![duplicate_mapping]).validate(),
            "Registry name \"zones.kitchen.light\" is used",
        );

        let mut collision = instance("kitchen", 1, far());
        collision.registry_names.insert(1, "living.red".into());
        assert_error_contains(
            Inventory(vec![collision, instance("living", 2, near())]).validate(),
            "Registry name \"living.red\" is used",
        );

        let unnamed_channel = Inventory(vec![instance(
            "kitchen",
            1,
            Channel::new("", 37, SpreadFactor::S8),
        )]);
        assert_error_contains(unnamed_channel.validate(), "has no name");

        let out_of_range = Inventory(vec![instance(
            "kitchen",
            1,
            Channel::new("far", 84, SpreadFactor::S8),
        )]);
        assert_error_contains(out_of_range.validate(), "outside 0..83");

        let two_names = Inventory(vec![
            instance("kitchen", 1, far()),
            instance("living", 2, Channel::new("near", 37, SpreadFactor::S8)),
        ]);
        assert_error_contains(two_names.validate(), "has two names");

        let two_numbers = Inventory(vec![
            instance("kitchen", 1, far()),
            instance("living", 2, Channel::new("far", 11, SpreadFactor::S8)),
        ]);
        assert_error_contains(two_numbers.validate(), "used for two numbers");

        let mixed = Inventory(vec![
            instance("kitchen", 1, far()),
            instance("living", 2, Channel::new("far", 37, SpreadFactor::S2)),
        ]);
        assert_error_contains(mixed.validate(), "must use one spreading factor");
    }

    #[test]
    fn spread_factor_by_channel() {
        let inventory = Inventory(vec![
            instance("kitchen", 1, Channel::new("a", 37, SpreadFactor::S2)),
            instance("hallway", 2, Channel::new("a", 37, SpreadFactor::S2)),
            instance("lab", 3, Channel::new("b", 11, SpreadFactor::S8)),
            instance(
                "shed",
                4,
                Channel {
                    number: 5,
                    ..Channel::default()
                },
            ),
        ]);
        let by_channel = inventory.spread_factor_by_channel().unwrap();
        let want: BTreeMap<u8, SpreadFactor> = [
            (37, SpreadFactor::S2),
            (11, SpreadFactor::S8),
            (5, SpreadFactor::S8),
        ]
        .into_iter()
        .collect();
        assert_eq!(by_channel, want);
    }

    #[test]
    fn spread_factor_by_channel_conflict() {
        let inventory = Inventory(vec![
            instance("kitchen", 1, Channel::new("a", 37, SpreadFactor::S8)),
            instance("living", 2, Channel::new("a", 37, SpreadFactor::S2)),
        ]);
        assert!(inventory.spread_factor_by_channel().is_err());
    }

    #[test]
    fn channel_names() {
        let inventory = Inventory(vec![
            instance("kitchen", 1, far()),
            instance("living", 2, near()),
        ]);
        let names: Vec<(u8, String)> = inventory.channel_names().into_iter().collect();
        assert_eq!(
            names,
            vec![(11, "near".to_string()), (37, "far".to_string())]
        );
    }

    #[test]
    fn config_renders_literal() {
        assert!(Config::none().rust_literal().is_none());
        let config = Config::new(500u32);
        assert_eq!(config.rust_literal().as_deref(), Some("500"));
        assert_eq!(format!("{config:?}"), "Config(500)");
    }
}
