# BleRiot

BleRiot is a compact request/response protocol for reading and writing named
integer registers on low-power RF nodes. A Linux hub polls the nodes and bridges
their registers to an external [Registry](https://github.com/burgrp/reg)
service. Registry change requests become idempotent absolute register
assignments.

The radio uses GFSK with BLE Coded PHY framing: S8 provides about 125 kbps for
maximum range, while S2 provides about 500 kbps at shorter range. It is not a
standard BLE connection: BleRiot selects raw RF channels and uses its own fixed
packet, addressing, transaction, and encryption rules.

## Architecture

```text
Registry service
       ^  provide values / consume assignments
       |
Linux hub: lib/site
  - inventory and per-node XTEA keys
  - one polling scheduler per RF channel
  - retries, liveness, Registry publication, diagnostics
       |
       | USB HID or native USB bulk
       v
MCP2210 or PY32F403 --SPI-- PAN211x radio   one dongle per active channel
       |
       | BLE-compatible raw RF framing (S8 ~125 kbps / S2 ~500 kbps)
       v
nodes sharing that channel
```

Each independent group uses one half-duplex RX/TX radio channel. The hub permits
one in-flight `GET` or `SET` transaction on a channel, including its retries and
reply wait. Different channels have independent transaction lanes and run
concurrently.

The [MCP2210 dongle](dongle/mcp2210) is a passive USB-to-SPI bridge driving a
PAN211x. The bridge runs factory firmware, not a user-built radio application.
The Linux host owns keys, RF register operations, and protocol scheduling.

The [PY32F403 dongle](dongle/py32f403) runs radio operations in its own firmware.
It exchanges complete RF packets through native USB bulk endpoints.
Its firmware is still written in TinyGo: the Rust HAL does not support the
PY32F403 yet.
The host retains protocol state and keys.
Its initial reply guard is 1 ms instead of the MCP2210's 20 ms.
USB enumeration and RF functional tests passed with both dongle types.
The [same-type comparison](dongle/py32f403/README.md#same-type-measurements-2026-12-02)
records measured latency and retry counts for MCP2210/MCP2210 and PY32/PY32 pairs.
Sustained performance and exact turnaround timing still require hardware validation.

## Protocol Summary

Every packet is 13 bytes: a four-byte plaintext source address, a one-byte
plaintext packet version, and one XTEA-encrypted eight-byte block containing
type, flags, register tag, and raw `int32` value. The four packet types are:

| Value | Type | Transaction |
|---:|---|---|
| `0x00` | `GET` | Hub asks for a register; node replies with `VALUE`. |
| `0x01` | `VALUE` | Node returns the current value or `NULL`. |
| `0x02` | `SET` | Hub assigns an absolute value or `NULL`; node replies with `ACK`. |
| `0x03` | `ACK` | Node confirms receipt of a `SET`; resulting state may settle asynchronously. |

There is no transaction token. Channel ownership serializes requests, and the
hub accepts a reply only when its source, register, and response type match the
active transaction. See the [authoritative protocol specification](lib/README.md)
for packet fields, pacing, retry, and register semantics.

## Repository Layout

| Path | Responsibility |
|---|---|
| [lib](lib) | The library crates and the authoritative protocol specification. |
| [lib/shared](lib/shared) | `bleriot-shared`: a `no_std` crate for host and firmware with the packet codec, configuration, firmware manifests, and chip profiles. Its `std` feature adds the inventory model, conversions, and Rust literals. |
| [lib/node](lib/node) | `bleriot-node`: the `no_std`, allocation-free firmware runtime for `GET` and `SET`, the PAN211x transport, and optional PY32 and Embassy glue. |
| [lib/site](lib/site) | `bleriot-site`: the Linux host engine, polling bridge, diagnostics, CLI, and dongle adapters. |
| [lib/site/registry](lib/site/registry) | `bleriot-registry`: the Registry provider client. |
| [lib/site/mcp2210](lib/site/mcp2210) | `bleriot-mcp2210`: the MCP2210 USB-HID driver. |
| [lib/site/py32dongle](lib/site/py32dongle) | `bleriot-py32dongle`: the host driver of the PY32F403 dongle. |
| [drivers/pan211x](drivers/pan211x) | `pan211x`: the `no_std` PAN211x driver for BLE long-range mode. |
| [drivers/bb/spi](drivers/bb/spi) | `bb-spi`: the `no_std` bit-banged 3-wire SPI master. |
| [example/bob](example/bob) | Reference device type (`bob-spec`), Embassy firmware (`bob`), and inventory-driven host executable (`bob-dev`). |
| [dongle/mcp2210](dongle/mcp2210) | MCP2210 hardware and setup. |
| [dongle/py32f403](dongle/py32f403) | PY32F403 hardware, TinyGo firmware, USB protocol, and setup. |
| [bob](bob) | Reference node PCB. |
| [sub/hw-kicad](sub/hw-kicad) | Shared KiCad symbols and footprints. |

Register identity is a permanent, nonzero per-device-type `u16` tag.
Deployments are ordinary Rust `Inventory` values; there is no JSON descriptor.
`node build` generates the firmware entry point that bakes the address, key,
channel, spreading factor, and config of one instance into its firmware.

All crates are in one Cargo workspace. The host tests run with
`cargo test --workspace`. The firmware builds need the
`thumbv6m-none-eabi` Rust target; flashing and RTT need
[pyOCD](https://pyocd.io/).

## Quick Start

Run the reference hub against a Registry service:

```sh
cargo run -p bob-dev -- hub --registry http://localhost:8080 --sweep-interval 1s
```

The hub discovers PY32 and MCP2210 dongles and assigns them to inventory channels. It
starts with no dongle attached and brings channels online as dongles appear.
Install the shipped udev rules first so the hub can use USB devices without
root; see [USB access](lib/site/README.md#usb-access).

Useful optional flags include `--timeout 50ms`, `--retries 3`,
`--diagnostics bleriot`, and `--diag-interval 1s`. The persistent `--debug` flag
may appear before or after the subcommand:

```sh
cargo run -p bob-dev -- --debug hub --registry http://localhost:8080 --diagnostics bleriot
```

Create an inventory identity, then build and flash the reference firmware:

```sh
rustup target add thumbv6m-none-eabi
cargo run -p bob-dev -- node new
cargo run -p bob-dev -- node build --name bob --flash --rtt
```

`node new` works offline and prints an `Instance` stub with a random nonzero
address and XTEA key. `node build` selects the inventory instance,
generates its baked firmware entry point, and follows the build and pyOCD policy
declared by the device type's firmware manifest.

The reference firmware exposes `bob.led` as the single writable LED register;
it controls the green LED. The red LED is reserved for connection status: off
while hub packets are arriving, and a 200 ms pulse once per second after
10 seconds without a packet.

## Documentation

- [Protocol specification](lib/README.md): authoritative wire format, RF,
  transactions, reliability, register model, and identity.
- [Host library](lib/site/README.md): inventory, commands, polling scheduler,
  Registry behavior, USB access, and diagnostics.
- [Diagnostic metrics](lib/site/DIAGNOSTICS.md): schema 10 catalog, accounting
  rules, and Prometheus examples.
- [PY32F403 dongle](dongle/py32f403/README.md): hardware, USB framing, firmware,
  flashing, and performance verification.
- [MCP2210 dongle](dongle/mcp2210/README.md): hardware, HID/SPI transport, LEDs,
  Linux setup, and hardware-test scope.

## Licenses

Software uses the [MIT license](LICENSE).
Hardware designs use [Creative Commons Attribution-ShareAlike 4.0](LICENSE-HARDWARE).
Third-party dependencies retain their original licenses.
