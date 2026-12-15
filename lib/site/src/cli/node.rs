//! `node`: firmware, debugging, and identity operations for inventory nodes.

use anyhow::{Context, Result, bail};
use bleriot_shared::inventory::{Instance, Inventory};

use super::generate::{literal_crates, render_entry_point, run_gen};
use super::new::{OsRandom, run_new};
use super::{NodeCommand, resolve_instance};
use crate::firmware::{self, BuildOptions, Request};

pub(super) fn run(inventory: &Inventory, command: NodeCommand) -> Result<()> {
    match command {
        NodeCommand::Build {
            name,
            disassembly,
            flash,
            rtt,
        } => {
            let instance = resolve_firmware_instance(inventory, &name.name)?;
            let source = render_entry_point(instance)
                .with_context(|| format!("instance {:?}", instance.name))?;
            let mut request = firmware_request(instance)?;
            request.source = source;
            request.config_crates = instance
                .config
                .rust_literal()
                .map(|literal| literal_crates(&literal))
                .unwrap_or_default();
            firmware::build(
                &request,
                BuildOptions {
                    disassembly,
                    flash,
                    rtt,
                },
            )
        }
        NodeCommand::Gen { name } => run_gen(inventory, &name.name, &mut std::io::stdout().lock()),
        NodeCommand::New => run_new(inventory, &mut OsRandom, &mut std::io::stdout().lock()),
        NodeCommand::Rtt { name } => firmware::rtt(&firmware_request(resolve_firmware_instance(
            inventory, &name.name,
        )?)?),
        NodeCommand::Gdb { name } => firmware::gdb(&firmware_request(resolve_firmware_instance(
            inventory, &name.name,
        )?)?),
        NodeCommand::InstallPack { name } => firmware::install_pack(&firmware_request(
            resolve_firmware_instance(inventory, &name.name)?,
        )?),
    }
}

/// Validates the inventory and selects an instance whose device type has a
/// firmware manifest. Disabled instances remain available.
pub(crate) fn resolve_firmware_instance<'a>(
    inventory: &'a Inventory,
    name: &str,
) -> Result<&'a Instance> {
    inventory.validate().context("inventory")?;
    let instance = resolve_instance(inventory, name)?;
    if instance.device_type.firmware.is_none() {
        bail!(
            "node {:?} device type {:?} has no importable firmware manifest",
            instance.name,
            instance.device_type.name
        );
    }
    Ok(instance)
}

fn firmware_request(instance: &Instance) -> Result<Request> {
    let Some(manifest) = instance.device_type.firmware else {
        bail!("node {:?} has no firmware manifest", instance.name);
    };
    Ok(Request {
        instance_name: instance.name.clone(),
        manifest,
        chip: instance.device_type.chip,
        ..Request::default()
    })
}

#[cfg(test)]
mod tests {
    use super::super::testutil::sample_instance;
    use super::*;

    #[test]
    fn resolve_firmware_instance_requires_manifest() {
        let inventory = Inventory(vec![sample_instance()]);
        assert_eq!(
            resolve_firmware_instance(&inventory, "").unwrap().name,
            "kitchen"
        );
        let mut no_firmware = sample_instance();
        no_firmware.device_type.firmware = None;
        let err = resolve_firmware_instance(&Inventory(vec![no_firmware]), "kitchen")
            .unwrap_err()
            .to_string();
        assert!(err.contains("has no importable firmware manifest"), "{err}");
    }

    #[test]
    fn resolve_firmware_instance_allows_disabled() {
        let mut disabled = sample_instance();
        disabled.disabled = true;
        let inventory = Inventory(vec![disabled]);
        assert_eq!(
            resolve_firmware_instance(&inventory, "kitchen")
                .unwrap()
                .name,
            "kitchen"
        );
        let request = firmware_request(&inventory[0]).unwrap();
        assert_eq!(
            (request.instance_name.as_str(), request.manifest.package),
            ("kitchen", "acme-board-fw")
        );
        assert_eq!(request.chip.pyocd_target, "py32f030x8");
    }
}
