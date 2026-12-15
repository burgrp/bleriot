//! Host-side model of a BleRiot node.
//!
//! A [`Descriptor`] maps wire register IDs to names, hub-side types, access
//! modes, and value conversions. A [`Node`] couples a descriptor with the
//! node's name, RF channel, and provisioned identity (address and XTEA key).

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use bleriot_shared::conversion::{json_kind, saturate_i32};
use bleriot_shared::inventory::{Conversion, ConversionError, Instance, RegType, Value};

pub use bleriot_shared::config::{ADDR_LEN, KEY_LEN};

/// One resolved register of a node descriptor.
#[derive(Clone, Debug)]
pub struct Register {
    /// Wire register ID (the permanent tag).
    pub id: u16,
    /// Driver-facing register name.
    pub name: String,
    /// Complete Registry name published by the hub. Empty keeps the default
    /// `"<device>.<register>"` name.
    pub registry_name: String,
    /// Registry-facing value type.
    pub typ: RegType,
    /// Ignore Registry writes when true.
    pub read_only: bool,
    /// Value conversion. After [`Descriptor::new`], `decode` is always set and
    /// `encode` is unset exactly when the register is read-only.
    pub conversion: Conversion,
    /// Metadata merged into the Registry record.
    pub metadata: BTreeMap<String, String>,
}

impl Register {
    /// Creates a register with the default conversion for `typ`.
    pub fn new(id: u16, name: impl Into<String>, typ: RegType) -> Register {
        Register {
            id,
            name: name.into(),
            registry_name: String::new(),
            typ,
            read_only: false,
            conversion: Conversion::default(),
            metadata: BTreeMap::new(),
        }
    }

    /// Converts a raw node value into a Registry value.
    pub fn decode(&self, raw: i32) -> Result<Value, ConversionError> {
        match &self.conversion.decode {
            Some(decode) => decode(raw),
            None => Err(format!("register {:?} has no decoder", self.name).into()),
        }
    }

    /// Converts a Registry request into a raw node value.
    pub fn encode(&self, value: &Value) -> Result<i32, ConversionError> {
        match &self.conversion.encode {
            Some(encode) => encode(value),
            None => Err(format!("register {:?} is read-only", self.name).into()),
        }
    }
}

/// Invalid register table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescriptorError(String);

impl fmt::Display for DescriptorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DescriptorError {}

/// A node's register table with lookup by wire ID and by name.
#[derive(Clone, Debug, Default)]
pub struct Descriptor {
    /// Descriptor metadata, for example the device type name.
    pub metadata: BTreeMap<String, String>,
    /// Registers in declaration order.
    pub registers: Vec<Register>,
    by_id: HashMap<u16, usize>,
    by_name: HashMap<String, usize>,
}

impl Descriptor {
    /// Builds and validates a descriptor: IDs nonzero and unique, names unique,
    /// conversions consistent with the access mode. It installs the default
    /// conversion of the register type for omitted functions.
    pub fn new(
        metadata: BTreeMap<String, String>,
        mut registers: Vec<Register>,
    ) -> Result<Descriptor, DescriptorError> {
        let mut by_id = HashMap::with_capacity(registers.len());
        let mut by_name = HashMap::with_capacity(registers.len());
        for (index, register) in registers.iter_mut().enumerate() {
            if register.id == 0 {
                return Err(DescriptorError(format!(
                    "register {:?} has reserved ID 0x0000",
                    register.name
                )));
            }
            if by_id.insert(register.id, index).is_some() {
                return Err(DescriptorError(format!(
                    "duplicate register ID 0x{:04X}",
                    register.id
                )));
            }
            if by_name.insert(register.name.clone(), index).is_some() {
                return Err(DescriptorError(format!(
                    "duplicate register name {:?}",
                    register.name
                )));
            }
            let conversion = &mut register.conversion;
            if register.read_only {
                if conversion.encode.is_some() {
                    return Err(DescriptorError(format!(
                        "read-only register {:?} must not define Conversion.encode",
                        register.name
                    )));
                }
                if conversion.decode.is_none() {
                    conversion.decode = default_conversion(&register.name, register.typ).decode;
                }
            } else {
                if conversion.decode.is_some() != conversion.encode.is_some() {
                    return Err(DescriptorError(format!(
                        "writable register {:?} must define both Conversion.decode and Conversion.encode",
                        register.name
                    )));
                }
                if conversion.decode.is_none() {
                    *conversion = default_conversion(&register.name, register.typ);
                }
            }
        }
        Ok(Descriptor {
            metadata,
            registers,
            by_id,
            by_name,
        })
    }

    /// Builds the descriptor of an inventory instance. Each register tag becomes
    /// its wire ID, and each register gets its resolved Registry name.
    pub fn from_instance(instance: &Instance) -> Result<Descriptor, DescriptorError> {
        let device_type = &instance.device_type;
        let registers = device_type
            .registers
            .iter()
            .map(|register| Register {
                id: register.tag,
                name: register.name.clone(),
                registry_name: instance.registry_name(register),
                typ: register.typ,
                read_only: register.read_only,
                conversion: register.conversion.clone(),
                metadata: register.metadata.clone(),
            })
            .collect();
        let metadata = BTreeMap::from([("device".to_string(), device_type.name.clone())]);
        Descriptor::new(metadata, registers)
    }

    /// Returns the register with wire ID `id`.
    pub fn by_id(&self, id: u16) -> Option<&Register> {
        self.by_id.get(&id).map(|&index| &self.registers[index])
    }

    /// Returns the register named `name`.
    pub fn by_name(&self, name: &str) -> Option<&Register> {
        self.by_name.get(name).map(|&index| &self.registers[index])
    }
}

/// Returns the Registry conversion implied by a register type.
fn default_conversion(name: &str, typ: RegType) -> Conversion {
    let name = name.to_string();
    match typ {
        RegType::Bool => Conversion::new(
            |raw| Ok(Value::Bool(raw != 0)),
            move |value| match value {
                Value::Bool(flag) => Ok(i32::from(*flag)),
                other => {
                    Err(format!("register {name:?} expects bool, got {}", json_kind(other)).into())
                }
            },
        ),
        RegType::Float => {
            Conversion::new(|raw| Ok(Value::from(f64::from(raw))), numeric_encode(name))
        }
        RegType::Int => {
            Conversion::new(|raw| Ok(Value::from(i64::from(raw))), numeric_encode(name))
        }
    }
}

fn numeric_encode(name: String) -> impl Fn(&Value) -> Result<i32, ConversionError> + Send + Sync {
    move |value| {
        let number = match value {
            Value::Number(number) => number.as_f64(),
            _ => None,
        };
        match number {
            Some(number) => Ok(saturate_i32(number.round())),
            None => Err(format!("register {name:?}: expected a numeric value").into()),
        }
    }
}

/// A node's per-device address and secret key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// RF address.
    pub address: [u8; ADDR_LEN],
    /// XTEA key.
    pub key: [u8; KEY_LEN],
}

/// Identity or address parse failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError(String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

/// Parses a hex address and a 32-digit hex key.
pub fn parse_identity(address: &str, key: &str) -> Result<Identity, ParseError> {
    let address = parse_address(address).map_err(|err| ParseError(format!("address: {err}")))?;
    let bytes = decode_hex(key).map_err(|err| ParseError(format!("key: {err}")))?;
    let key: [u8; KEY_LEN] = bytes.try_into().map_err(|bytes: Vec<u8>| {
        ParseError(format!("key: must be {KEY_LEN} bytes, got {}", bytes.len()))
    })?;
    Ok(Identity { address, key })
}

/// Parses an address from hex in the written byte order, for example
/// `"0xA3F2B841"` or `"A3F2B841"`.
pub fn parse_address(text: &str) -> Result<[u8; ADDR_LEN], ParseError> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    let bytes = decode_hex(digits)?;
    bytes.try_into().map_err(|bytes: Vec<u8>| {
        ParseError(format!("must be {ADDR_LEN} bytes, got {}", bytes.len()))
    })
}

/// Decodes a hex string with an even number of digits.
pub fn decode_hex(text: &str) -> Result<Vec<u8>, ParseError> {
    if !text.len().is_multiple_of(2) {
        return Err(ParseError("odd length hex string".into()));
    }
    (0..text.len())
        .step_by(2)
        .map(|index| {
            text.get(index..index + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| ParseError(format!("invalid hex byte {:?}", &text[index..])))
        })
        .collect()
}

/// Formats bytes as uppercase hex without separators.
pub fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// The host's complete view of one node.
#[derive(Clone, Debug)]
pub struct Node {
    /// Inventory instance name.
    pub name: String,
    /// Raw RF channel.
    pub channel: u8,
    /// Register table.
    pub descriptor: Descriptor,
    /// RF address.
    pub address: [u8; ADDR_LEN],
    /// XTEA key.
    pub key: [u8; KEY_LEN],
}

impl Node {
    /// Pairs a descriptor with an identity under a node name and RF channel.
    pub fn new(
        name: impl Into<String>,
        channel: u8,
        descriptor: Descriptor,
        identity: Identity,
    ) -> Node {
        Node {
            name: name.into(),
            channel,
            descriptor,
            address: identity.address,
            key: identity.key,
        }
    }

    /// Builds the engine and bridge view of an inventory instance.
    pub fn from_instance(instance: &Instance) -> Result<Node, DescriptorError> {
        let descriptor = Descriptor::from_instance(instance)?;
        Ok(Node::new(
            instance.name.clone(),
            instance.channel.number,
            descriptor,
            Identity {
                address: instance.address,
                key: instance.key,
            },
        ))
    }

    /// Returns the register with wire ID `id`.
    pub fn by_id(&self, id: u16) -> Option<&Register> {
        self.descriptor.by_id(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bleriot_shared::conversion::numeric_value;
    use bleriot_shared::inventory::{Channel, DeviceType, Register as InventoryRegister};
    use serde_json::json;

    fn sample_registers() -> Vec<Register> {
        let mut temperature = Register::new(7911, "outdoor.temperature", RegType::Float);
        temperature.conversion = Conversion::new(
            |raw| Ok(Value::from(f64::from(raw) / 100.0)),
            |value| Ok(saturate_i32((numeric_value(value)? * 100.0).round())),
        );
        temperature.metadata.insert("unit".into(), "celsius".into());
        vec![
            temperature,
            Register::new(6470, "outdoor.humidity", RegType::Int),
            Register::new(4466, "aux.relay", RegType::Bool),
        ]
    }

    fn sample() -> Descriptor {
        Descriptor::new(
            BTreeMap::from([("hw_rev".into(), "1.3".into())]),
            sample_registers(),
        )
        .unwrap()
    }

    #[test]
    fn indexes() {
        let descriptor = sample();
        assert_eq!(descriptor.registers.len(), 3);
        assert_eq!(descriptor.by_id(7911).unwrap().name, "outdoor.temperature");
        assert_eq!(descriptor.by_name("aux.relay").unwrap().id, 4466);
        assert!(descriptor.by_id(0xFFFF).is_none());
    }

    #[test]
    fn decode() {
        let descriptor = sample();
        assert_eq!(
            descriptor.by_id(7911).unwrap().decode(1234).unwrap(),
            json!(12.34)
        );
        assert_eq!(
            descriptor.by_id(6470).unwrap().decode(57).unwrap(),
            json!(57)
        );
        let relay = descriptor.by_id(4466).unwrap();
        assert_eq!(relay.decode(0).unwrap(), json!(false));
        assert_eq!(relay.decode(1).unwrap(), json!(true));
    }

    #[test]
    fn encode() {
        let descriptor = sample();
        let temperature = descriptor.by_id(7911).unwrap();
        assert_eq!(temperature.encode(&json!(12.34)).unwrap(), 1234);
        assert_eq!(
            descriptor
                .by_id(6470)
                .unwrap()
                .encode(&json!(57.0))
                .unwrap(),
            57
        );
        let relay = descriptor.by_id(4466).unwrap();
        assert_eq!(relay.encode(&json!(true)).unwrap(), 1);
        assert_eq!(relay.encode(&json!(false)).unwrap(), 0);
        assert!(
            relay.encode(&json!(42.0)).is_err(),
            "bool register accepted a number"
        );
        assert!(
            temperature.encode(&json!("nope")).is_err(),
            "numeric register accepted a string"
        );
    }

    #[test]
    fn float_round_trip() {
        let descriptor = sample();
        let temperature = descriptor.by_id(7911).unwrap();
        for wire in [0, 1, 1234, -2500, 32000] {
            let value = temperature.decode(wire).unwrap();
            assert_eq!(
                temperature.encode(&value).unwrap(),
                wire,
                "round trip {wire} -> {value}"
            );
        }
    }

    #[test]
    fn default_float_conversion() {
        let descriptor = Descriptor::new(
            BTreeMap::new(),
            vec![Register::new(1, "value", RegType::Float)],
        )
        .unwrap();
        let register = descriptor.by_id(1).unwrap();
        assert_eq!(register.decode(42).unwrap(), json!(42.0));
        assert_eq!(register.encode(&json!(42.4)).unwrap(), 42);
    }

    #[test]
    fn read_only_conversion() {
        let mut register = Register::new(1, "temperature", RegType::Float);
        register.read_only = true;
        register.conversion = Conversion::decode_only(|raw| Ok(Value::from(f64::from(raw) / 10.0)));
        let descriptor = Descriptor::new(BTreeMap::new(), vec![register]).unwrap();
        let register = descriptor.by_id(1).unwrap();
        assert_eq!(register.decode(253).unwrap(), json!(25.3));
        assert!(
            register.conversion.encode.is_none(),
            "read-only conversion has an encoder"
        );
        let mut default_read_only = Register::new(2, "gpio", RegType::Int);
        default_read_only.read_only = true;
        let descriptor = Descriptor::new(BTreeMap::new(), vec![default_read_only]).unwrap();
        assert_eq!(descriptor.by_id(2).unwrap().decode(3).unwrap(), json!(3));
    }

    #[test]
    fn new_descriptor_rejects_bad_table() {
        let bool_register = |id, name: &str| Register::new(id, name, RegType::Bool);
        let mut incomplete = Register::new(1, "a", RegType::Float);
        incomplete.conversion.decode = Some(std::sync::Arc::new(|raw| Ok(Value::from(raw))));
        let mut encoder_on_read_only = Register::new(1, "a", RegType::Float);
        encoder_on_read_only.read_only = true;
        encoder_on_read_only.conversion.encode = Some(std::sync::Arc::new(|_| Ok(0)));
        let cases = vec![
            ("zero id", vec![bool_register(0, "a")]),
            (
                "duplicate id",
                vec![bool_register(1, "a"), bool_register(1, "b")],
            ),
            (
                "duplicate name",
                vec![bool_register(1, "a"), bool_register(2, "a")],
            ),
            ("incomplete writable conversion", vec![incomplete]),
            ("encoder on read-only register", vec![encoder_on_read_only]),
        ];
        for (name, registers) in cases {
            assert!(
                Descriptor::new(BTreeMap::new(), registers).is_err(),
                "expected error for {name}"
            );
        }
    }

    #[test]
    fn from_instance_resolves_registry_names() {
        let mut instance = Instance {
            name: "kitchen".into(),
            address: [1, 2, 3, 4],
            key: [7; KEY_LEN],
            channel: Channel::new("far", 37, Default::default()),
            device_type: DeviceType {
                name: "bob".into(),
                registers: vec![
                    InventoryRegister {
                        tag: 1,
                        name: "green".into(),
                        ..Default::default()
                    },
                    InventoryRegister {
                        tag: 2,
                        name: "red".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        instance
            .registry_names
            .insert(1, "zones.kitchen.light".into());
        let node = Node::from_instance(&instance).unwrap();
        assert_eq!(
            (node.name.as_str(), node.channel, node.address, node.key),
            ("kitchen", 37, [1, 2, 3, 4], [7; 16])
        );
        assert_eq!(
            node.descriptor.metadata.get("device").map(String::as_str),
            Some("bob")
        );
        assert_eq!(node.by_id(1).unwrap().registry_name, "zones.kitchen.light");
        assert_eq!(node.by_id(2).unwrap().registry_name, "kitchen.red");
    }

    #[test]
    fn parse_address_cases() {
        let cases = [
            ("plain hex", "A3F2B841", Some([0xA3, 0xF2, 0xB8, 0x41])),
            ("0x prefix", "0xA3F2B841", Some([0xA3, 0xF2, 0xB8, 0x41])),
            ("0X prefix", "0XCCA00002", Some([0xCC, 0xA0, 0x00, 0x02])),
            ("lowercase", "ccaa0001", Some([0xCC, 0xAA, 0x00, 0x01])),
            ("too short", "A3F2B8", None),
            ("too long", "A3F2B84100", None),
            ("odd length", "A3F2B8412", None),
            ("non-hex", "ZZZZZZZZ", None),
            ("empty", "", None),
        ];
        for (name, input, want) in cases {
            assert_eq!(parse_address(input).ok(), want, "{name}");
        }
    }

    #[test]
    fn parse_identity_cases() {
        let good_key = "00112233445566778899AABBCCDDEEFF";
        let identity = parse_identity("0xCCA00002", good_key).unwrap();
        assert_eq!(identity.address, [0xCC, 0xA0, 0x00, 0x02]);
        assert_eq!(
            identity.key,
            [
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
                0xEE, 0xFF
            ]
        );
        assert!(parse_identity("ZZ", good_key).is_err());
        assert!(parse_identity("CCA00002", "0011223344").is_err());
        assert!(parse_identity("CCA00002", "ZZ112233445566778899AABBCCDDEEFF").is_err());
    }

    #[test]
    fn hex_formatting() {
        assert_eq!(hex_upper(&[0xCC, 0x81, 0x0A]), "CC810A");
        assert_eq!(decode_hex("cc810a").unwrap(), vec![0xCC, 0x81, 0x0A]);
    }
}
