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

The [PY32F403 dongle](dongle/py32f403) runs radio operations in TinyGo firmware.
It exchanges complete RF packets through native USB bulk endpoints.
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
| [lib](lib) | The Go library module and authoritative protocol specification. |
| [lib/shared](lib/shared) | Build-tag-free packages shared by host and TinyGo: packet codec, configuration, inventory, conversions, and chip profiles. |
| [lib/node](lib/node) | Allocation-free firmware runtime for `GET` and `SET`. |
| [lib/site](lib/site) | Linux host engine, polling bridge, diagnostics, CLI, and radio drivers. |
| [example/bob](example/bob) | Reference device type, TinyGo firmware, and inventory-driven host executable. |
| [dongle/mcp2210](dongle/mcp2210) | MCP2210 hardware, host HID transport, and setup. |
| [dongle/py32f403](dongle/py32f403) | PY32F403 hardware, TinyGo firmware, USB protocol, and setup. |
| [bob](bob) | Reference node PCB. |
| [sub/hw-kicad](sub/hw-kicad) | Shared KiCad symbols and footprints. |

Register identity is a permanent, nonzero per-device-type `uint16` tag.
Deployments are ordinary Go `inventory.Inventory` values; there is no JSON
descriptor. `bleriot node build` generates the TinyGo entry point that bakes one
instance's address, key, channel, spread factor, and config into its firmware.

## Quick Start

Run the reference hub against a Registry service:

```sh
cd example/bob
go run ./cmd/dev hub --registry http://localhost:8080 --sweep-interval 1s
```

The hub discovers PY32 and MCP2210 dongles and assigns them to inventory channels. It
starts with no dongle attached and brings channels online as dongles appear.
Install the shipped udev rules first so the hub can use USB devices without
root; see [USB access](lib/site/README.md#usb-access).

Useful optional flags include `--timeout 50ms`, `--retries 3`,
`--diagnostics bleriot`, and `--diag-interval 1s`. The persistent `--debug` flag
may appear before or after the subcommand:

```sh
go run ./cmd/dev --debug hub --registry http://localhost:8080 --diagnostics bleriot
```

Create and flash an inventory identity from the reference module:

```sh
cd example/bob
go run ./cmd/dev node new
go run ./cmd/dev node build --name bob --flash --rtt
```

`node new` works offline and prints an `inventory.Instance` stub with a random
nonzero address and XTEA key. `node build` selects the inventory instance,
generates its baked firmware entry point, and follows the build and pyOCD policy
declared by the device type's firmware manifest.

The reference firmware exposes `bob.led` as the single writable LED register;
it controls the green LED. The red LED is reserved for connection status: off
while hub packets are arriving, and a 200 ms pulse once per second after five
seconds without a packet.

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
