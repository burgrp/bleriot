# site — BleRiot host library

`lib/site` is the Linux host library for BleRiot.
A site program supplies its inventory as Go values.
The host owns node keys, register tables, retries, channel scheduling, and the
Registry client.
It supports [MCP2210](../../dongle/mcp2210) USB-to-SPI dongles and
[PY32F403](../../dongle/py32f403) native USB bulk dongles.

For every BleRiot register the hub acts as a
[Registry](https://github.com/burgrp/reg) provider: it publishes the register's
value and turns consumer change requests into BleRiot `SET` operations.

> Import path: `github.com/burgrp/bleriot/lib/site` (part of the single `lib`
> module). See the [protocol spec](../README.md) for the wire format and
> transaction semantics this implements.

There is **no JSON configuration or generated register descriptor**. A
deployment is a Go program: it declares an
[`inventory.Inventory`](../shared/inventory) and hands it to
[`cli.Start`](cli), which builds the `bleriot` command tree (cobra) around it.
Only the TinyGo firmware entry point is generated, to bake one instance's
identity and config into its image.

```go
package main

import (
	"github.com/burgrp/bleriot/lib/site/cli"
	"github.com/burgrp/bleriot/lib/shared/inventory"

	bob "github.com/burgrp/bleriot/example/bob/spec"
)

func main() {
    cli.Start(inventory.Inventory{
        {
            Name:    "bob",
            Address: [4]byte{ /* random RF address */ },
            Key:     [16]byte{ /* XTEA key */ },
            Channel: inventory.Channel{Name: "far", Number: 37},
            Type:    bob.Type(),
            Config:  bob.Config{DefaultLedPeriod: 500},
        },
    })
}
```

A complete, runnable site binary lives in
[`../../example/bob/cmd/dev`](../../example/bob/cmd/dev). The firmware itself is
the importable `bob` package.

### Disabling a device in the hub

Set the single property `Disabled: true` on `inventory.Instance`, alongside
`Name`. Omitting it or setting it to `false` preserves existing behavior.
The hub does not serve a disabled device: it issues no GET or SET for it,
publishes none of its regular or diagnostic registers, and allocates no radio
for a channel containing only disabled devices. Other devices sharing the
channel remain active.

The full inventory is still validated, including disabled entries.
`Inventory.Enabled()` returns a new slice of enabled devices in their original
order without modifying the inventory passed to other commands. Explicit
selection with `node build --name`, generation, builds, flashing, and debugging
therefore remain available for disabled devices.
`Disabled` is not baked into firmware and does not change the generated source.
Changing it requires rebuilding and restarting the hub, not reflashing the node.
It is neither a physical power-off command nor a safety interlock for device
outputs.

---

## Commands

`cli.Start` provides two BleRiot deployment subcommands (alongside Cobra's
built-in `help` and `completion` commands):

```
hub   bridge the inventory's RF nodes to the Registry
node  build, debug, and provision inventory nodes
```

```sh
cd ../../example/bob
go run ./cmd/dev hub --registry http://localhost:8080
go run ./cmd/dev --debug hub                    # enable debug-level application logs
go run ./cmd/dev node gen --name bob            # inspect the generated firmware entry point
go run ./cmd/dev node new                       # create a new inventory identity
```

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

A `Chip` bundles the MCU tool targets — `TinygoTarget` (tinygo
`--target`), `PyocdTarget` (pyocd target name), and `CmsisPack` (pyocd CMSIS
pack). The `puya` package
provides built-in profiles for PY32F002A/B, every PY32F003 density, and every
PY32F030 density; declare a `Chip{...}` on a device type to support other MCUs.
The device type's `firmware.Manifest` supplies its runtime import path and
board-owned TinyGo and pyOCD policy.

`node new` generates a random nonzero RF address and XTEA key and prints a paste-ready
`inventory.Instance{}` stub. It is entirely offline and requires no device or
probe. `node gen` bakes an inventory instance's stored address, key, channel,
spread factor, online timeout and `Config` into the generated firmware entry
point. It touches no hardware and emits the file to stdout for inspection.

`node build [--name NAME] [--disassembly] [--flash] [--rtt]` builds a node from
the deployment inventory. It creates a private build module under
`.bleriot/firmware/<instance>`, generates the entry point, and invokes the board
runtime's `Run` function with the baked identity and config. Build stages always
run once in the order build, disassembly, flash, then RTT.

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
It does not use hidraw, HID reports, cgo, or libusb.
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

The [`inventory`](../shared/inventory) package is the type-safe model of a
deployment. It is part of [`lib/shared`](../shared) — shared with the firmware so
both sides agree on register tags and the identity format — not host-only
code.

- **`Register`** — one register of a device type. Its `Tag` (a `uint16`, like a
  protobuf field number) is its permanent wire identity: unique and non-zero
  within the device type, never reused once retired. Slice order is irrelevant.
  `Type` selects the default Registry value conversion; an optional
  `Conversion` supplies fallible `Decode` and `Encode` functions. `ReadOnly`
  registers may define `Decode` alone, and the bridge ignores all consumer
  writes to them.
- **`DeviceType`** — a shared, per-type register table (`Name` + `Registers`),
  authored once in the device-type module and returned by its `Type()` function.
- **`Instance`** — one physical device: its `Name`, random RF `Address`, XTEA
  `Key`, RF `Channel`, and device `Type`, plus optional `OnlineTimeout`,
  `RegistryNames`, and device-specific `Config`. `OnlineTimeout` controls how
  long the firmware reports online after a valid packet; zero uses the
  10-second default. `RegistryNames` is a partial map from permanent register
  tags to complete deployment-specific Registry names; omitted tags keep the
  default `<instance>.<register>` name.
- **`Channel`** — a raw RF channel `Number` in 0..83 ($2400+N$ MHz), together
  with the `SpreadFactor` every node on it uses. It is not a standard BLE logical
  channel. Spreading factor is a property of the channel (a dongle transmits one
  factor at a time), and `Validate` rejects inconsistent assignments. Declare
  each channel once and share that value across instances; the zero
  `SpreadFactor` is the highest-range S8.
  Each channel also has a required, unique `Name` (e.g. `"far"`) that scopes its
  per-channel [diagnostic registers](#diagnostics).
- **`Inventory`** — the full set of devices. `Validate()` enforces unique
  non-zero tags per device type, unique instance names and nonzero addresses, one spreading factor per
  channel, a non-empty one-to-one mapping between channel numbers and names,
  valid Registry name mappings, and unique final Registry names.

Registry name remapping is deployment policy, so it belongs on an `Instance`
rather than its reusable `DeviceType`. The mapping is keyed by stable wire tag
and replaces the complete default name:

```go
RegistryNames: inventory.RegistryNames{
    spec.RegChannel1: "zones.kitchen.valves.radiator",
},
```

The hub still addresses `spec.RegChannel1` on the wire and retains the driver's
original register name. Empty destinations, unknown tags (including registers
disabled from that instance's type), and collisions with any mapped or default
name in the inventory are rejected before the hub starts.

The RF address and key are generated by `node new`, stored in inventory, and
baked into firmware by `node build` ([protocol §11.5](../README.md#115-node-identity)).

### Device-type modules

A device type is its own dual-target Go module:

- `Config` is shared by host and firmware.
- `Type() inventory.DeviceType` describes the register table and carries its
  `firmware.Manifest`. It is compiled into
  both targets, but the firmware never calls it, so TinyGo's dead-code
  elimination strips it (and the `inventory` package it references) from the
  image. Register conversion functions therefore execute on the hub only, even
  when they use floating-point sensor mathematics such as an NTC beta equation.
- The firmware package exports `Run(node.Provisioning, Config)`. A site program
  declares an inventory and hands it to [`lib/site/cli`](cli).

### Generated firmware entry point

There is no provisioning page in flash. Instead, a small generated Go file
(`//go:build tinygo`, gitignored) bakes one inventory instance's identity and
config into the firmware image. `bleriot node build` writes it in the private
build module, and `bleriot node gen` emits the same source to stdout:

```go
//go:build tinygo

// Code generated by "bleriot node gen"; DO NOT EDIT.
package main

import (
  devicefw "example.com/acme/board/fw"
  "example.com/acme/board/fw/spec"
  "github.com/burgrp/bleriot/lib/node"
  "github.com/burgrp/bleriot/lib/node/watchdog"
  "time"
)

func main() {
  watchdog.Start()
  devicefw.Run(node.Provisioning{
    Address:      [4]byte{ /* random RF address */ },
    Key:          [16]byte{ /* XTEA key */ },
    Channel:      37,
    SpreadFactor: 0,
    OnlineTimeout: 30 * time.Second, // optional; zero uses the 10-second default
  }, spec.Config{ /* device config */ })
}
```

`inventory.Instance.OnlineTimeout` is optional and is baked into
`node.Provisioning.OnlineTimeout`; zero uses the firmware runtime's 10-second
default. The other provisioning fields (address, key, channel, spread factor)
live in the shared [`lib/node`](../node) package. The `Config` literal is
rendered from the inventory value with `%#v`. The generated package imports the
board runtime and passes both values to `Run`. It starts the
[hardware watchdog](../README.md#123-hardware-watchdog) first.

---

## Layout

| Path | Responsibility |
|------|----------------|
| [`cli`](cli) | The `bleriot` command tree: `cli.Start(Inventory)` plus the `hub` and `node` subcommands. |
| [`fwbuild`](fwbuild) | Private firmware module generation and structured TinyGo/pyOCD/objdump execution. |
| [`../shared/inventory`](../shared/inventory) | The inventory-as-code model: `Register`/`DeviceType`/`Instance`/`Inventory` and `Validate`. Shared with the firmware. |
| [`../shared/firmware`](../shared/firmware) | Typed firmware build and flash profiles owned by board modules. |
| [`../shared/conversion`](../shared/conversion) | Hub-side `Scale` and `Linear` factories for writable register conversions. The code is referenced by shared device specs but stripped from firmware as unreachable. |
| [`../shared/conversion/ntc`](../shared/conversion/ntc) | Read-only raw-ADC to Celsius conversion using an NTC thermistor's beta model. |
| [`../shared/puya`](../shared/puya) | Puya PY32 chip profiles and per-family memory-map constants. Shared with the firmware. |
| [`../shared/config`](../shared/config) | Identity primitives and constants (address/key lengths, spread factor), shared verbatim with the firmware. |
| [`engine`](engine) | Core protocol logic: XTEA codec per node, serialized `GET`/`VALUE` and `SET`/`ACK` transactions per channel, and per-attempt timeout + retransmit. |
| [`radio`](radio) | Transport-agnostic radio adapter: the `Dongle` interface (a single-channel RF endpoint that can `Send`/`Receive`), plus the hub-side `Radio` (receive loop) and node-side `NodeRadio`. The MCP2210 dongle is one `Dongle`; a future smart dongle would be another. |
| [`radio/mcpdongle`](radio/mcpdongle) | The `Dongle` implementation over an MCP2210 + PAN211x: brings up the radio, runs the per-packet PAN211x register sequence over USB-HID, and drives the status LEDs. |
| [`mcp2210`](mcp2210) | Low-level MCP2210 USB-HID-to-SPI driver (open by `/dev/hidraw*` path or USB serial, chip/GPIO/SPI config, SPI transfers), self-healing against stale/desynced HID responses. |
| [`node`](node) | Host-side node model: a register descriptor (wire ID → name/type/access/conversion) built from a device type, plus the provisioned identity (address + key). |
| [`bridge`](bridge) | Connects the engine to the Registry, interleaves ready nodes one GET at a time, and converts change requests into SETs. Full sweeps remain separate for each node. Decode errors publish `nil`; writes to read-only registers are ignored. |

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

Every provider starts at `nil`. A successful `GET` publishes the converted
value; protocol `NULL` publishes `nil` without conversion. Conversion failure
logs the raw value and also publishes `nil`, but still counts as successful
node contact. An isolated failed GET leaves that register's last publication
unchanged.

Provider metadata includes `type`, `readOnly`, the inventory `device` name, and
the driver's original `register` name and numeric `tag`. The latter two preserve
hardware provenance when the published Registry name is remapped.

Liveness is per node. Three consecutive sweeps with no successful transaction
mark the node offline and publish all of its registers as `nil` once. Any
successful GET or received SET acknowledgment resets the failure count and clears
the offline state; current values return through successful GETs.

Writable Registry requests are converted and sent as absolute `SET`
assignments. A Registry `nil` request becomes a `NULL` assignment. Requests for
read-only registers, including `nil`, are ignored. An `ACK` never updates the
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
registers. They are off by default. Schema 9 publishes process-lifetime hub,
per-node `transaction.get.*`/`transaction.set.*`, packet, and per-channel
connection metrics. Rates and windowed increases are derived by consumers.

Hot paths update atomics without Registry I/O. Every `--diag-interval` (default
1 s), one publisher snapshots the complete catalog and sends at most one batch
containing changed values plus a distributed TTL-refresh cohort. A failed batch
is retried on the next interval.

See [BleRiot Diagnostic Metrics](DIAGNOSTICS.md) for the complete schema 10 path
catalog, accounting identities and examples, latency formulas, escaping,
cardinality, Prometheus queries, and restart semantics.
