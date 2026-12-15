# site — BleRiot host library

`lib/site` (`bleriot-site`) is the Linux host library for BleRiot.
A site program supplies its inventory as Rust values.
The host owns node keys, register tables, retries, channel scheduling, and the
Registry client.
It supports [MCP2210](../../dongle/mcp2210) USB-to-SPI dongles and
[PY32F403](../../dongle/py32f403) native USB bulk dongles.

For every BleRiot register the hub acts as a
[Registry](https://github.com/burgrp/reg) provider: it publishes the register's
value and turns consumer change requests into BleRiot `SET` operations.

> Crate: `bleriot-site`, a member of the repository's Cargo workspace. See the
> [protocol spec](../README.md) for the wire format and transaction semantics
> this implements.

There is **no JSON configuration or generated register descriptor**. A
deployment is a Rust program: it declares an
[`Inventory`](../shared/src/inventory.rs) and hands it to
[`cli::start`](src/cli/mod.rs), which builds the command tree (clap) around it.
Only the firmware entry point is generated, to bake one instance's identity and
config into its image.

```rust
use std::process::ExitCode;

use bleriot_shared::config::SpreadFactor;
use bleriot_shared::inventory::{Channel, Instance, Inventory};

fn main() -> ExitCode {
    bleriot_site::cli::start(Inventory(vec![Instance {
        name: "bob".into(),
        address: [/* random RF address */],
        key: [/* XTEA key */],
        channel: Channel::new("far", 37, SpreadFactor::S8),
        device_type: bob_spec::device_type(),
        config: bob_spec::Config { default_led_period: 500 }.into(),
        ..Instance::default()
    }]))
}
```

A complete, runnable site binary lives in
[`../../example/bob/dev`](../../example/bob/dev) (package `bob-dev`).
The firmware itself is the `bob` crate.

### Disabling a device in the hub

Set the single property `disabled: true` on `Instance`, alongside
`name`. Omitting it or setting it to `false` preserves existing behavior.
The hub does not serve a disabled device: it issues no GET or SET for it,
publishes none of its regular or diagnostic registers, and allocates no radio
for a channel containing only disabled devices. Other devices sharing the
channel remain active.

The full inventory is still validated, including disabled entries.
`Inventory::enabled()` returns a new inventory of enabled devices in their
original order without modifying the inventory passed to other commands. Explicit
selection with `node build --name`, generation, builds, flashing, and debugging
therefore remain available for disabled devices.
`disabled` is not baked into firmware and does not change the generated source.
Changing it requires rebuilding and restarting the hub, not reflashing the node.
It is neither a physical power-off command nor a safety interlock for device
outputs.

---

## Commands

`cli::start` provides two BleRiot deployment subcommands (alongside the
built-in `help` command):

```
hub   bridge the inventory's RF nodes to the Registry
node  build, debug, and provision inventory nodes
```

```sh
cargo run -p bob-dev -- hub --registry http://localhost:8080
cargo run -p bob-dev -- --debug hub              # enable debug-level application logs
cargo run -p bob-dev -- node gen --name bob      # inspect the generated firmware entry point
cargo run -p bob-dev -- node new                 # create a new inventory identity
```

`RUST_LOG` overrides the log filter, for example `RUST_LOG=bleriot_site=trace`.

The hub discovers the connected USB radio dongles automatically and assigns them
to the channels the inventory uses, so there is no dongle flag. It always starts,
even with no dongle connected: each RF channel stays offline until a dongle
becomes available. Dongles are assigned dynamically — plugging one in brings up
an orphan channel, and unplugging it frees the device to be reassigned, possibly
to a different channel, when it returns. USB serials provide stable selectors
across hidraw renumbering, but a channel is not pinned to one physical dongle.

The hub prefers PY32 dongles when both types are available.
Each request uses the live device's guard: 1 ms for PY32 or 20 ms for MCP2210.
A replacement cannot transmit a request with an insufficient guard.
Registration validates the maximum supported guard plus 10 ms of reply headroom.
The default 50 ms timeout therefore supports both types, including later replacements.

### `hub` flags

Runtime/deploy settings are command-line flags, not inventory data:

| Flag | Default | Meaning |
|------|---------|---------|
| `--registry` | `$REGISTRY` | Registry service URL. |
| `--hub-address` | `FFFFFF01` | 4-byte hub source address (hex), used as SRC in outgoing packets. |
| `--timeout` | `50ms` | Hub per-attempt response wait (protocol §9), separate from each node's provisioned online timeout. |
| `--retries` | `3` | Retransmissions after the first attempt (§9). |
| `--sweep-interval` | `1s` | Minimum start-to-start interval between a node's full register sweeps; ready nodes take turns one GET at a time. |
| `--ttl` | `30s` | Registry provider TTL. |
| `--diagnostics` | — (off) | Publish hub-synthesised diagnostic registers under this Registry namespace prefix (e.g. `diag`). Empty disables them. See [Diagnostics](#diagnostics). |
| `--diag-interval` | `1s` | How often changed diagnostics are coalesced into one Registry batch. |

A `Chip` bundles the MCU tool targets: `rust_target` (the Cargo `--target`
triple), `pyocd_target` (the pyOCD target name), and `cmsis_pack` (the pyOCD
CMSIS pack). The `puya` module provides built-in profiles for PY32F002A/B,
every PY32F003 density, and every PY32F030 density; declare a `Chip { .. }` on
a device type to support other MCUs. The device type's `firmware::Manifest`
names its firmware crate (`package`) and supplies the board-owned Cargo
(`features`, `opt_level`) and pyOCD policy.

`node new` generates a random nonzero RF address and XTEA key and prints a paste-ready
`Instance { .. }` stub. It is entirely offline and requires no device or
probe. `node gen` bakes an inventory instance's stored address, key, channel,
spread factor, online timeout and config into the generated firmware entry
point. It touches no hardware and emits the file to stdout for inspection.

`node build [--name NAME] [--disassembly] [--flash] [--rtt]` builds a node from
the deployment inventory. It creates a private Cargo package under
`.bleriot/firmware/<instance>` in the workspace root. The package's generated
`main.rs` calls the firmware crate's `run` function with the baked identity and
config. `cargo metadata` locates the firmware crate, `bleriot-node`, and every
crate that the config literal names; they must be workspace members or
dependencies. The build runs `cargo build --release` for the chip's Rust target
and writes `image.elf` next to the generated sources. Build stages always run
once in the order build, disassembly, flash, then RTT.

`node rtt`, `node gdb`, and `node install-pack` operate directly without a
firmware build. Commands selecting an existing node accept `--name`; it may be
omitted when the inventory contains exactly one node.

### USB access

#### MCP2210

The MCP2210 dongle appears as a `/dev/hidraw*` node that is root-only by
default, so the `hub` would otherwise need `sudo`. Install the udev rule shipped
with the dongle hardware design — [`../../dongle/mcp2210/99-bleriot-mcp2210.rules`](../../dongle/mcp2210/99-bleriot-mcp2210.rules) —
to grant access to the local desktop user and the `plugdev` group instead:

```sh
sudo cp ../../dongle/mcp2210/99-bleriot-mcp2210.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=hidraw --action=change
```

Re-plug the dongle if it was already connected, and make sure your user is in
the `plugdev` group (`id` should list it; otherwise `sudo usermod -aG plugdev
$USER` and re-login). The rule matches the MCP2210 by its USB ID `04d8:00de`.

#### PY32F403

The PY32 dongle uses `/dev/bus/usb` and the Linux USB device filesystem.
It does not use hidraw, HID reports, or libusb.
Install its [udev rule](../../dongle/py32f403/99-bleriot-py32.rules):

```sh
sudo cp ../../dongle/py32f403/99-bleriot-py32.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=usb --action=change
```

The rule matches VID/PID `1209:7071` and product `BleRiot PY32F403`.
After installing the rule, replug the dongle.
The local desktop user and members of `plugdev` receive access.
See the [dongle guide](../../dongle/py32f403/README.md) for firmware and validation steps.

---

## Inventory model

The [`inventory`](../shared/src/inventory.rs) module is the type-safe model of
a deployment. It is part of [`lib/shared`](../shared) (`bleriot-shared` with its
`std` feature), next to the `no_std` code that the firmware uses, so both sides
agree on register tags and the identity format.

- **`Register`** — one register of a device type. Its `tag` (a `u16`, like a
  protobuf field number) is its permanent wire identity: unique and non-zero
  within the device type, never reused once retired. Vector order is irrelevant.
  `typ` selects the default Registry value conversion; an optional
  `conversion` supplies fallible `decode` and `encode` functions. `read_only`
  registers may define `decode` alone, and the bridge ignores all consumer
  writes to them.
- **`DeviceType`** — a shared, per-type register table (`name` + `registers`),
  authored once in the device-type crate, for example as its `device_type()`
  function.
- **`Instance`** — one physical device: its `name`, random RF `address`, XTEA
  `key`, RF `channel`, and `device_type`, plus optional `online_timeout`,
  `registry_names`, and device-specific `config`. `online_timeout` controls how
  long the firmware reports online after a valid packet; zero uses the
  10-second default. `registry_names` is a partial map from permanent register
  tags to complete deployment-specific Registry names; omitted tags keep the
  default `<instance>.<register>` name.
- **`Channel`** — a raw RF channel `number` in 0..83 ($2400+N$ MHz), together
  with the `spread_factor` every node on it uses. It is not a standard BLE
  logical channel. Spreading factor is a property of the channel (a dongle
  transmits one factor at a time), and `validate` rejects inconsistent
  assignments. Declare each channel once with `Channel::new` and share that
  value across instances; the default `SpreadFactor` is the highest-range S8.
  Each channel also has a required, unique `name` (e.g. `"far"`) that scopes its
  per-channel [diagnostic registers](#diagnostics).
- **`Inventory`** — the full set of devices. `validate()` enforces unique
  non-zero tags per device type, unique instance names and nonzero addresses, one spreading factor per
  channel, a non-empty one-to-one mapping between channel numbers and names,
  valid Registry name mappings, and unique final Registry names.

Registry name remapping is deployment policy, so it belongs on an `Instance`
rather than its reusable `DeviceType`. The mapping is keyed by stable wire tag
and replaces the complete default name:

```rust
registry_names: BTreeMap::from([(spec::REG_CHANNEL1, "zones.kitchen.valves.radiator".into())]),
```

The hub still addresses `spec::REG_CHANNEL1` on the wire and retains the driver's
original register name. Empty destinations, unknown tags (including registers
disabled from that instance's type), and collisions with any mapped or default
name in the inventory are rejected before the hub starts.

The RF address and key are generated by `node new`, stored in inventory, and
baked into firmware by `node build` ([protocol §11.5](../README.md#115-node-identity)).

### Device-type crates

A device type is described by a small `no_std` spec crate that the host and the
firmware share (for example [`bob-spec`](../../example/bob/spec)):

- `Config`, the register tag constants, and the `firmware::Manifest` are
  available on both targets.
- A `host` feature adds `device_type()`, which returns the register table, and
  the `RustLiteral` implementation of `Config` (`rust_literal_struct!`). Only
  the site program enables the feature. The firmware never links the
  `inventory` model, so register conversions run on the hub only, even when
  they use floating-point sensor mathematics such as an NTC beta equation.
- The firmware crate (for example [`bob`](../../example/bob)) exports `entry`
  (the `cortex_m_rt::entry` attribute) and `run(Provisioning, Config) -> !`.
  Put its hardware code under `#[cfg(target_os = "none")]` and its MCU
  dependencies in a `[target.'cfg(target_os = "none")'.dependencies]` table, so
  `cargo test --workspace` tests its device logic on the host.

A site program declares an inventory and hands it to
[`cli::start`](src/cli/mod.rs).

### Generated firmware entry point

There is no provisioning page in flash. Instead, a small generated `main.rs`
(in the gitignored `.bleriot/` directory) bakes one inventory instance's
identity and config into the firmware image. `node build` writes it in the
private build package, and `node gen` emits the same source to stdout:

```rust
// Code generated by "bleriot node gen"; DO NOT EDIT.
#![no_std]
#![no_main]

#[bob::entry]
fn main() -> ! {
    bob::run(
        bleriot_node::Provisioning {
            address: [/* random RF address */],
            key: [/* XTEA key */],
            channel: 37,
            spread_factor: bleriot_node::SpreadFactor::S8,
            online_timeout: ::core::time::Duration::new(30, 0),
        },
        bob_spec::Config { default_led_period: 500, },
    )
}
```

`Instance::online_timeout` is optional and is baked into
`Provisioning::online_timeout`; zero uses the firmware runtime's 10-second
default. The config literal is rendered from the inventory value through the
`RustLiteral` trait. The build adds every crate that the literal names (here
`bob_spec`) as a dependency of the generated package.

---

## Layout

| Path | Responsibility |
|------|----------------|
| [`src/cli`](src/cli) | The command tree: `cli::start(Inventory)` plus the `hub` and `node` subcommands. |
| [`src/firmware.rs`](src/firmware.rs) | Private firmware package generation and structured Cargo/pyOCD/objdump execution. |
| [`../shared/src/inventory.rs`](../shared/src/inventory.rs) | The inventory-as-code model: `Register`/`DeviceType`/`Instance`/`Inventory` and `validate`. |
| [`../shared/src/firmware.rs`](../shared/src/firmware.rs) | Typed firmware build and flash profiles owned by device-type crates. Shared with the firmware. |
| [`../shared/src/conversion.rs`](../shared/src/conversion.rs) | Hub-side `scale` and `linear` factories for writable register conversions. |
| [`../shared/src/conversion/ntc.rs`](../shared/src/conversion/ntc.rs) | Read-only raw-ADC to Celsius conversion using an NTC thermistor's beta model. |
| [`../shared/src/literal.rs`](../shared/src/literal.rs) | `RustLiteral`, which renders config values into the generated entry point. |
| [`../shared/src/puya.rs`](../shared/src/puya.rs) | Puya PY32 chip profiles and per-family memory-map constants. Shared with the firmware. |
| [`../shared/src/config.rs`](../shared/src/config.rs) | Identity primitives and constants (address/key lengths, spread factor), shared verbatim with the firmware. |
| [`src/engine`](src/engine) | Core protocol logic: XTEA codec per node, serialized `GET`/`VALUE` and `SET`/`ACK` transactions per channel, and per-attempt timeout + retransmit. |
| [`src/radio`](src/radio) | Transport-agnostic radio adapter: the `Dongle` trait (a single-channel RF endpoint that can `send`/`receive`), plus the hub-side `Radio` (receive loop), the node-side `NodeRadio`, and the reconnecting supervisor. |
| [`src/radio/mcp2210`](src/radio/mcp2210) | The `Dongle` implementation over an MCP2210 + PAN211x: brings up the radio, runs the per-packet PAN211x register sequence over USB-HID, and drives the status LEDs. |
| [`mcp2210`](mcp2210) | `bleriot-mcp2210`: the low-level MCP2210 USB-HID-to-SPI driver (open by `/dev/hidraw*` path or USB serial, chip/GPIO/SPI config, SPI transfers), self-healing against stale/desynced HID responses. |
| [`../py32-dongle`](../py32-dongle) | `bleriot-py32-dongle`: the PY32F403 dongle driver over the Linux USB device filesystem. |
| [`registry`](registry) | `bleriot-registry`: the Registry provider client (per-register providers and batch publication). |
| [`src/node.rs`](src/node.rs) | Host-side node model: a register descriptor (wire ID → name/type/access/conversion) built from a device type, plus the provisioned identity (address + key). |
| [`src/bridge`](src/bridge) | Connects the engine to the Registry, interleaves ready nodes one GET at a time, and converts change requests into SETs. Full sweeps remain separate for each node. Decode errors publish `null`; writes to read-only registers are ignored. |
| [`tests`](tests), [`benches`](benches) | The in-memory loopback test of the engine and the node runtime, and the two-dongle functional tests and benchmarks. |

---

## Runtime behavior

Each inventory RF channel is an independent half-duplex transaction group. The
engine keeps one persistent lane per channel and permits one in-flight `GET` or
`SET`, including retries and its reply wait. A physical radio can disconnect and
be replaced without creating a second lane. Different channels run
concurrently.

The host accepts a response only while it owns that channel and only when the
source, register, and response type match the active transaction. No transaction
token is carried on the wire. The default 50 ms per-attempt timeout and three
retransmissions allow up to four sends. A first-attempt success releases the
channel immediately. After a retry succeeds, after a final timeout, or after
caller cancellation following a successful send, the engine keeps the channel
for a bounded response drain and consumes late packets before admitting the next
transaction. Caller cancellation cannot abort that drain. Send errors are not
retried.

The radio reports the turnaround guard encoded on every request. A node waits
that guard before every response. Channel setup fails if the guard plus 10 ms of
reply headroom exceeds `--timeout`. The response drain lasts the larger of 10 ms
and that guard-plus-headroom window.

### Polling scheduler and fairness

The bridge runs one scheduler per RF channel. Ready nodes take turns one GET
at a time, rather than one full register sweep at a time. Registers within a
node are still read in descriptor order; a node with one register need not
wait for another node's eighteen-register sweep to finish.

`--sweep-interval` sets the minimum start-to-start interval between a node's
full sweeps. If a sweep finishes early, only that node waits while other ready
nodes continue. If it takes longer, the next sweep can start on that node's
next turn. Another node's register count therefore does not lengthen a single
round of turns, though transaction times, retries, and shared SETs still affect
delays. This is not a latency guarantee during RF failures.

Adding or removing a node wakes the scheduler; channels remain independent.
A full sweep is still assessed as failed only after all registers of that node
have been visited. Diagnostic schema 10 reports GET gaps and full sweeps
separately from transaction success rates.

### Registry publication and liveness

Every provider starts at `null`. A successful `GET` publishes the converted
value; protocol `NULL` publishes `null` without conversion. Conversion failure
logs the raw value and also publishes `null`, but still counts as successful
node contact. An isolated failed GET leaves that register's last publication
unchanged.

Provider metadata includes `type`, `readOnly`, the inventory `device` name, and
the driver's original `register` name and numeric `tag`. The latter two preserve
hardware provenance when the published Registry name is remapped.

Liveness is per node. Three consecutive sweeps with no successful transaction
mark the node offline and publish all of its registers as `null` once. Any
successful GET or received SET acknowledgment resets the failure count and clears
the offline state; current values return through successful GETs.

Writable Registry requests are converted and sent as absolute `SET`
assignments. A Registry `null` request becomes a `NULL` assignment. Requests for
read-only registers, including `null`, are ignored. An `ACK` never updates the
provider optimistically: it confirms only that the node received the request.
Normal polling rounds observe and publish the current value, which may remain
old or intermediate while an asynchronous action settles. Provider TTL defaults
to 30 seconds, and pending publications are coalesced so a slow Registry consumer
receives the latest value.

---

## Resilience

- The MCP2210 transport **self-heals** from a desynced HID stream: if an aborted
  session left a stale response queued on the device, `command` discards
  mismatched responses until it reads the one matching its request.
- MCP2210 HID commands and SPI progress are bounded. A silent USB device or a
  bridge that remains in SPI-in-progress state is failed instead of blocking the
  receive loop; receive-side transport failures close and reopen the dongle just
  like send failures.
- Polling rounds continue after timeouts, so a node that comes up later or
  reboots is discovered again and resumes publication.

---

## Diagnostics

With `--diagnostics <prefix>` the hub publishes a set of synthetic, **read-only**
Registry registers describing its own RF health, in addition to the device
registers. They are off by default. Schema 10 publishes process-lifetime hub,
per-node `transaction.get.*`/`transaction.set.*`, packet, and per-channel
connection metrics. Rates and windowed increases are derived by consumers.

Hot paths update atomics without Registry I/O. Every `--diag-interval` (default
1 s), one publisher snapshots the complete catalog and sends at most one batch
containing changed values plus a distributed TTL-refresh cohort. A failed batch
is retried on the next interval.

See [BleRiot Diagnostic Metrics](DIAGNOSTICS.md) for the complete schema 10 path
catalog, accounting identities and examples, latency formulas, escaping,
cardinality, Prometheus queries, and restart semantics.

---

## Testing

`cargo test --workspace` runs the host tests of every crate. It includes an
in-memory loopback test (`tests/loopback.rs`), in which the real engine and the
real `bleriot-node` runtime exchange packets through simulated dongles.

The functional tests and benchmarks need two USB radio dongles and the
`dongles` feature. Two variables select the dongles as `mcp2210:` or `py32:`
followed by a USB serial or a device path. Without the variables, the tests
are skipped.

```sh
BLERIOT_DONGLE_HUB=mcp2210:0001746423 BLERIOT_DONGLE_NODE=mcp2210:0001744916 \
    cargo test -p bleriot-site --features dongles --test dongles
BLERIOT_DONGLE_HUB=... BLERIOT_DONGLE_NODE=... \
    cargo bench -p bleriot-site --features dongles --bench dongles
```

The repository [Makefile](../../Makefile) has `functest` and `bench` targets
with default selectors.
