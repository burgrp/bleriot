//! `node new`: a paste-ready inventory instance with a new random identity.

use std::io::{self, Write};

use anyhow::{Context, Result};
use bleriot_shared::config::{ADDR_LEN, KEY_LEN};
use bleriot_shared::inventory::Inventory;

/// A source of random bytes.
pub(crate) trait Random {
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<()>;
}

/// The operating system's random source.
pub(crate) struct OsRandom;

impl Random for OsRandom {
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<()> {
        getrandom::fill(buf).map_err(|err| io::Error::other(err.to_string()))
    }
}

pub(crate) fn run_new(
    inventory: &Inventory,
    random: &mut dyn Random,
    out: &mut dyn Write,
) -> Result<()> {
    let address = random_address(inventory, random)?;
    let mut key = [0u8; KEY_LEN];
    random.fill(&mut key).context("generating key")?;
    out.write_all(instance_stub(&address, &key).as_bytes())?;
    Ok(())
}

// Generates a nonzero address that the inventory does not use yet.
pub(crate) fn random_address(
    inventory: &Inventory,
    random: &mut dyn Random,
) -> Result<[u8; ADDR_LEN]> {
    loop {
        let mut address = [0u8; ADDR_LEN];
        random.fill(&mut address).context("generating address")?;
        if address != [0; ADDR_LEN] && !inventory.iter().any(|instance| instance.address == address)
        {
            return Ok(address);
        }
    }
}

fn hex_array(bytes: &[u8]) -> String {
    let items: Vec<String> = bytes.iter().map(|byte| format!("0x{byte:02X}")).collect();
    format!("[{}]", items.join(", "))
}

// Renders an `Instance` literal with the new identity filled in and TODO
// placeholders that do not compile until they are replaced.
fn instance_stub(address: &[u8; ADDR_LEN], key: &[u8; KEY_LEN]) -> String {
    format!(
        "Instance {{
    name: \"TODO\".into(),
    address: {},
    key: {},
    channel: TODO, // e.g. a shared Channel value
    device_type: TODO, // e.g. spec::device_type()
    config: TODO, // device config, e.g. spec::Config {{ .. }}.into(), or Config::none()
    ..Instance::default()
}},
",
        hex_array(address),
        hex_array(key)
    )
}

#[cfg(test)]
mod tests {
    use super::super::testutil::sample_instance;
    use super::*;
    use bleriot_shared::inventory::Instance;

    struct Scripted(Vec<u8>);

    impl Random for Scripted {
        fn fill(&mut self, buf: &mut [u8]) -> io::Result<()> {
            if self.0.len() < buf.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "exhausted"));
            }
            let rest = self.0.split_off(buf.len());
            buf.copy_from_slice(&self.0);
            self.0 = rest;
            Ok(())
        }
    }

    #[test]
    fn prints_stub() {
        let inventory = Inventory(vec![sample_instance()]);
        let mut random = Scripted([vec![0x10, 0x20, 0x30, 0x40], (1..=16).collect()].concat());
        let mut out = Vec::new();
        run_new(&inventory, &mut random, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("name: \"TODO\".into(),"), "{out}");
        assert!(out.contains("address: [0x10, 0x20, 0x30, 0x40],"), "{out}");
        assert!(
            out.contains("key: [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10],"),
            "{out}"
        );
    }

    #[test]
    fn random_address_skips_reserved_and_duplicate() {
        let inventory = Inventory(vec![Instance {
            address: [1, 2, 3, 4],
            ..Instance::default()
        }]);
        let mut random = Scripted(vec![0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            random_address(&inventory, &mut random).unwrap(),
            [5, 6, 7, 8]
        );
    }

    #[test]
    fn exhausted_random_source_fails() {
        let err = run_new(
            &Inventory::default(),
            &mut Scripted(vec![1, 2]),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("generating address"), "{err}");
    }
}
