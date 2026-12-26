# BleRiot Protocol Specification

Hardware-independent specification for the BleRiot IoT register protocol.

> This is also the README of the [`lib`](.) module
> (`github.com/burgrp/bleriot/lib`), the single library that implements this
> specification. The module is split into:
>
> - [`shared`](shared) — neutral, dependency-free, build-tag-free packages used by
>   both firmware and host: `protocol` (packet codec + XTEA, §4–§8), `config`
>   (identity primitives and constants, §11.5), `inventory` (the
>   inventory-as-code model, §11), and `puya` (PY32 chip profiles and memory maps).
> - [`node`](node) — the firmware-side runtime (receive/dispatch loop, §7–§8).
> - [`site`](site) — the host hub library; see [site/README.md](site/README.md).

---

## 1. Overview

BleRiot is a hub-initiated request/response protocol for reading and writing
named integer registers on low-power RF nodes.

- **Topology:** star — one hub, many nodes
- **Initiator:** hub only
- **Register type:** `int32` (signed 32-bit integer)
- **Transactions:** `GET` → `VALUE` and idempotent absolute `SET` → `ACK`

Nodes are divided into independent groups by RF channel. Each group has one
half-duplex RX/TX radio and at most one in-flight transaction. Groups on
different channels transact concurrently.

---

## 2. RF Physical Layer

These parameters define the current BleRiot radio link:

| Parameter | Value |
|---|---|
| Channel | Raw RF channel 0..83 ($2400+N$ MHz) and one spread factor per independent node group |
| Sync word | Four-byte destination address (§3) |
| Data rate | S8: approximately 125 kbps; S2: approximately 500 kbps |
| Modulation | GFSK |
| Framing | PAN211x BLE-compatible raw packet format: preamble, sync word, PDU, three-byte CRC, and whitening |
| PDU size | 13 bytes, fixed |

This is not a standard BLE connection. BleRiot selects raw RF channels and uses
its own packet, addressing, transaction, and encryption rules.

The channel number is written directly to the PAN211x RF channel register, so
channel $N$ is centered at $2400+N$ MHz. The same number is used as the
proprietary whitening seed. It is not a standard BLE logical channel index.
Inventory validation accepts only channels 0..83 and the S8/S2 spread factors.

Each node's channel and spread factor are baked into its firmware (§11.5). All
nodes in a channel group use the same pair. The hub assigns one half-duplex radio
to each active group and may operate multiple groups concurrently.

For every transmission, the radio sync word is the destination's four-byte
address. A node configures its hardware receive address to its own address; hub
radios configure theirs to the hub address. The destination is therefore
filtered by the radio and is not repeated in the PDU.

### Node Radio Recovery

The [`node/pan211x`](node/pan211x) adapter reinitializes the radio after
30 seconds without a locally completed reply transmission. Transmission
does not confirm delivery to the hub. The adapter marks the node offline
and lets the application complete one poll before initialization.
After an initialization failure, including at startup, it waits five
seconds before the next attempt.

`StartNodeWithRecoveryHook` lets the application make its outputs safe
before recovery. `StartNode` does not add this step. The adapter reuses
the driver and SPI interface. Recovery needs no additional goroutine
or allocation. It reports only lost contact after a successful
transmission and the first error in each series of initialization failures.

Release `lib/v1.14.0` uses the released PAN211x driver `v1.0.2`.
The driver also returns an RX restoration error after successful transmission.
Tests passed with `GOWORK=off go test ./...`.
Because the public checksum database returned a temporary 404, the owner
approved direct downloads with `GOPROXY=direct`.
Only the affected commands used
`GONOSUMDB=github.com/burgrp/tinygo-drivers/pan211x`.
The downloaded version matches commit
`ab7f29e650a17a392c67b007aeac0dea270dea1c`; `go.sum` contains its checksums.
The public database did not verify the initial checksum.
The commands did not change persistent Go settings.

Release `lib/v1.14.2` uses PAN211x driver `v1.0.3` and bit-bang SPI driver
`bb/spi` `v1.0.1`.
These drivers keep each SCK and CS level for at least eight CPU cycles.
Thus an SCK pulse cannot become shorter than the PAN211x minimum when the
compiler inlines the pin writes (PAN211x reference manual V1.6, §9.2.3).

---

## 3. Device Addressing

Each node has a random **four-byte address**, generated for its inventory entry
and baked into its firmware image. Addresses are opaque byte arrays and must be
unique within a deployment. The hub also has a four-byte source/receive address,
configured at runtime.

Reserved address: `0x00000000` — must not be assigned to any device.

---

## 4. Packet Format

All packets share the same fixed 13-byte structure:

```text
Offset  Size  Field
──────  ────  ─────────────────────────────────────────────────
0       4     SRC   — opaque source-device address bytes (plaintext)
4       1     VER   — packet format version 0x01 (plaintext)
5       8     BLOCK — XTEA encrypted block (see §5):
                        TYPE  (1 byte)  — packet type (see §6)
                        FLAGS (1 byte)  — NULL and GUARD (see §6)
                        REG   (2 bytes) — register address (uint16, little-endian)
                        VALUE (4 bytes) — int32, little-endian
──────  ────
Total: 13 bytes
```

The destination is not carried in the payload. It is encoded as the RF sync word (§2), which the receiver's hardware uses for filtering. A received packet is therefore always addressed to the receiving device.

`SRC` and `VER` are plaintext. The hub uses `SRC` to select the provisioned node
and its shared key before decrypting `BLOCK`; unknown source addresses are
discarded. Version values other than `0x01` are rejected.

All multi-byte fields inside BLOCK are **little-endian**.

---

## 5. Security

The eight-byte `BLOCK` is encrypted with 32-round **XTEA** using the node's
16-byte shared key (§11.5), interpreted as four little-endian `uint32` words.
The hub and that node use the same key in both directions.

There is no nonce, transaction token, message authentication code, or replay
protection. Plaintext `SRC` and `VER` are routing and format fields, not
authenticated metadata.

---

## 6. TYPE and FLAGS

### 6.1 TYPE

| Value | Name | Sender | Meaning |
|---:|---|---|---|
| `0x00` | `GET` | hub | Read the current register value. |
| `0x01` | `VALUE` | node | Return a register value in direct response to `GET`. |
| `0x02` | `SET` | hub | Apply an idempotent absolute register assignment. |
| `0x03` | `ACK` | node | Confirm receipt of a `SET` request. |

The node consumes packets with other type values without responding. The host
accepts only `VALUE` and `ACK` as response types.

### 6.2 NULL

`FLAGS` bit 0 is `NULL`; its meaning follows packet direction and type:

| Packet | `NULL=0` | `NULL=1` |
|---|---|---|
| `GET` | Normal request. | Not used by the host; the node's reply is still determined only by `Device.Read`. |
| `VALUE` | `VALUE` carries the current raw `int32`. | The register has no value; the receiver ignores `VALUE`, and the node encodes it as zero. |
| `SET` | `VALUE` is the absolute raw assignment. | Clear assignment; `VALUE` is undefined and the host encodes it as zero. |
| `ACK` | Ordinary `SET` received. | Clear `SET` received; echoes the request's `NULL` bit. |

### 6.3 GUARD

`FLAGS` bits 7–1 encode `GUARD`, an unsigned delay from 0 to 127 ms. The host
sets it on every `GET` and `SET` from the assigned radio's transmit-to-receive
turnaround requirement. After receiving a valid request, the node waits this
guard before **every** `VALUE` or `ACK`, allowing the half-duplex hub radio to
return to receive mode.

Both response types echo the request's GUARD bits as pacing metadata. Echoed
bits never request another wait. `VALUE` takes `NULL` only from `Device.Read`;
`ACK` echoes the `SET` request's `NULL` bit.

---

## 7. Transactions

### 7.1 Get

```text
Hub  -> Node    TYPE=GET    REG=R  VALUE=0
Node -> Hub     TYPE=VALUE  REG=R  VALUE=<current raw int32>
```

The node calls `Device.Read(R)` and returns its value and absence state. An
unknown register is a device policy decision; the runtime passes the tag to the
device unchanged.

### 7.2 Set

```text
Hub  -> Node    TYPE=SET  REG=R  VALUE=<absolute raw int32>
Node -> Hub     TYPE=ACK  REG=R  VALUE=0
```

After receiving `SET`, the node waits GUARD and sends `ACK` before calling
`Device.Write(R, value, null)`. The ACK confirms packet receipt only. `Write`
accepts or starts the assignment; the physical action may continue
asynchronously after it returns. Unknown and read-only tags may be ignored by
the device implementation, but their syntactically valid SET packets are still
acknowledged by the protocol runtime.

`SET` is an idempotent absolute assignment because a lost response causes the
hub to transmit the same request again, which may call `Device.Write` again.
Device writes must therefore make duplicate calls harmless. `ACK` confirms
neither acceptance nor completion of the requested action. The bridge publishes
only values observed by later `GET` transactions; while an action is in
progress, those GETs may return the previous or an intermediate state.

The node emits exactly one direct response per handled request and sends no
unsolicited protocol packets.

---

## 8. Channel Ownership and Response Matching

One channel group has one persistent transaction lane, even when its physical
radio is disconnected or replaced. A transaction owns that lane while queued
work is excluded, from its initial send through all retries, reply waits, and
any required response drain. Transactions on other channels use independent
lanes and proceed concurrently.

There is no transaction token in the packet. While a transaction owns its
channel, the host accepts a response only when all of these match:

- plaintext `SRC` selects the expected provisioned node and key;
- decoded `REG` equals the requested register;
- decoded type is `VALUE` for `GET` or `ACK` for `SET`.

Other valid responses are classified as orphans and cannot complete the active
or a later transaction. Unknown response types, unsupported versions, and
decode failures are rejected.

---

## 9. Reliability and Turnaround

RF delivery is best effort; the host provides bounded request retransmission:

1. Send the request and wait one per-attempt timeout for a matching response.
2. If the wait expires, retransmit the same operation and wait again. Update the
   reply guard if the assigned dongle changed.
3. After all attempts expire, retain channel ownership for a bounded response
  drain, consuming late responses, then return a timeout.

The default per-attempt timeout is 50 ms. The default retry count is three
retransmissions after the initial send, for at most four sends. A send error
is not retried. A first-attempt success releases the channel immediately. After
a retry succeeds, the engine drains responses before release because more than
one request may have produced a valid reply. Cancellation before any successful
send returns immediately; cancellation after a successful send also drains
before release. Caller cancellation cannot abort a required drain.

The host uses the live device's reply guard on each attempt.
It encodes whole milliseconds and clamps the value to 127 ms.
A supervised channel reports its maximum supported guard during registration.
Registration fails when that guard plus 10 ms of reply headroom exceeds the timeout.
A replacement cannot transmit a request whose encoded guard is too short.

The drain interval uses the largest transmitted guard plus 10 ms of headroom.
It is at least 10 ms.
It covers host receive latency and the latest valid node turnaround.
The configured timeout bounds this interval.

Because retries repeat an absolute `SET`, acknowledgment loss cannot turn a
write into a relative operation. A response arriving during the drain cannot
satisfy the next transaction; response matching still requires source,
register, and type.

---

## 10. Host Polling, Liveness, and Registry Publication

The hub runs one scheduler per RF channel and interleaves ready nodes one
register at a time. Registers within a node retain descriptor order. A node
does not wait for every other device's full register sweep before being polled
again; each ready node gets one turn before the next GET for the same node.

The configurable sweep interval defaults to one second and sets the minimum
start-to-start interval between a node's full register sweeps. If a sweep
finishes early, only that node waits. With slower polling, ready nodes continue
without an additional pause. Registry-originated SETs share the same
transaction queue; this scheduling policy changes neither the RF protocol nor
node firmware.

Each Registry provider starts with `nil`. A successful `GET` is converted and
published; protocol `NULL` bypasses conversion and publishes `nil`. A decode
error also publishes `nil`, but the response still counts as node activity.
Failed GETs retain the register's last publication until node-level liveness
declares the node unavailable.

Liveness uses consecutive wholly unsuccessful node sweeps. The default
threshold is three. Any successful `GET`, or an acknowledged `SET`, resets the
node's failure count. On reaching the threshold, the bridge publishes `nil` for
all registers once. Later successes clear the offline state, and successful
GETs republish current values.

Writable Registry requests are encoded and sent as ordinary or `NULL` `SET`
transactions. Read-only requests, including `NULL`, are ignored. An `ACK` is not
published optimistically; a subsequent scheduled GET supplies the Registry value.

---

## 11. Register Model and Node Identity

The protocol carries registers as bare `uint16` IDs on the wire (§4). Names,
types, access modes, conversions, and metadata are **hub-side knowledge** and are deliberately
absent from the wire format for performance and memory reasons. The mapping
between wire IDs and named, typed registers lives in the host as
**inventory-as-code**: a Go program that the host library compiles and runs.
There is no runtime descriptor exchange or generated register descriptor. The
only generated artifact is the firmware entry point that bakes in one inventory
instance's identity and config (§11.5).

This section defines the register model (tags, types, access modes, conversions), the
inventory-as-code authoring model (device types and instances), and the
node-identity path (baked into the firmware image).

### 11.1 Concepts

| Concept | Role | Source of truth | Carries wire IDs? |
|---------|------|-----------------|-------------------|
| **Device type** | A reusable, named register table (`Name` + `Registers`). Defines register *names*, tags, types, access modes, conversions, and metadata. | Hand-authored Go (device-type module's `Type()`) | Yes (tags) |
| **Instance** | One physical device: its name, address, key, channel, device type, optional online timeout, Registry name mappings, and config. Describes *what a node is and where it is*. | Hand-authored Go (the site inventory) | n/a |
| **Node identity** | The node's random `address` (§3) and shared `key` (§5). Per-device; the key is secret. | Generated by `bleriot node new`, stored in inventory, and baked into firmware (§11.5) | n/a |

The single most important rule: **a register's wire identity is its hand-assigned
`Tag`** (a `uint16`, like a protobuf field number) — unique and non-zero within a
device type, and **never reused** once retired. Because tags are stable by
construction, firmware and host cannot drift: reordering or extending a register
table never changes any existing register's wire ID.

```
device type (Go)                    ──┐
 (tag, name, access, conversion)      │
                                      ├─► host runtime ──► Registry bridge
instance (Go)                         │
 (address, key, channel, online timeout, names, config) ─┘
```

The wire format (§4) and the node-side protocol logic operate on a flat `uint16`
REG. The host maps each register's `Tag` to the `uint16` carried on the wire
(`REG = Tag`); the firmware likewise knows its registers by tag.

### 11.2 Device Type

A device type is a reusable register table, authored as Go source in the
device-type module and returned by its `Type()` function. Register names and
tags are unique within the type.

| Field      | Type                 | Description                                                  |
|------------|----------------------|-------------------------------------------------------------|
| name       | string               | Device-type name (e.g. `bob`)                               |
| registers  | list<Register>       | Register table (see §11.3)                                  |
| chip       | `inventory.Chip`     | TinyGo/pyOCD tool targets                                    |
| firmware   | `firmware.Manifest`  | Importable runtime and board-owned build/flash policy        |

### 11.3 Register

| Field      | Type                       | Description                                                   |
|------------|----------------------------|---------------------------------------------------------------|
| tag        | uint16                     | Permanent wire identity: unique, non-zero, never reused       |
| name       | string                     | Register name, unique within the device type                  |
| type       | enum                       | Registry-facing `int`, `float`, or `bool`                     |
| readOnly   | bool                       | Ignore all Registry writes when true                          |
| conversion | `inventory.Conversion`     | Optional raw-to-Registry and Registry-to-raw functions        |
| metadata   | map<string,string>         | Key-value pairs merged into the hub's register record         |

All registers carry `int32` on the wire (§4). `type`, `readOnly`, and
`conversion` are hub-side only: the node always sends and receives raw `int32`.
They are ordinary Go values in the device type's `Type()` function; they are not
serialized into the generated firmware entry point or sent over the radio.

`Conversion` contains two functions:

| Function | Direction | Contract |
|----------|-----------|----------|
| `Decode func(int32) (any, error)` | node raw value → Registry value | Called for successful non-NULL GETs |
| `Encode func(any) (int32, error)` | Registry request → node raw value | Called before a non-NULL SET |

The zero `Conversion` selects the natural conversion for `type`: `int32` maps
to `int64`, nonzero maps to `bool`, and `int32` maps to `float64`. A writable
custom conversion must provide both `Decode` and `Encode`. A read-only register
may provide `Decode` alone and must not provide `Encode`; it may also use the
zero conversion for default decoding. Inventory validation rejects every other
combination. The hub ignores all consumer writes to a read-only register,
including NULL writes, and publishes `readOnly: true` in its Registry metadata.
The firmware's `Device.Write` should still ignore that tag so the node enforces
the same hardware policy independently.

A NULL node value bypasses `Decode` and is published as `nil`. If `Decode`
returns an error for a non-NULL raw value, the bridge logs the raw value and
also publishes `nil`. The node did answer, so this is not treated as transport
loss.

The [`shared/conversion`](shared/conversion) package supplies invertible linear
factories. `Scale(factor)` exposes `raw*factor`; `Linear(factor, offset)` exposes
`raw*factor+offset`. Encoding performs the inverse, rounds to the nearest raw
integer, and saturates at the `int32` limits. For example, a writable
temperature stored in hundredths of a degree can expose degrees directly:

```go
inventory.Register{
  Tag:        4,
  Name:       "setpoint",
  Type:       inventory.TypeFloat,
  Conversion: conversion.Scale(0.01),
}
```

Nonlinear one-way conversions can keep sensor mathematics off the node. The
[`shared/conversion/ntc`](shared/conversion/ntc) package implements the NTC beta
equation and exposes degrees Celsius from a raw ADC code:

```go
inventory.Register{
  Tag:      5,
  Name:     "temperature",
  Type:     inventory.TypeFloat,
  ReadOnly: true,
  Conversion: ntc.Beta(ntc.BetaParams{
    ADCMax:              4095,
    FixedResistance:     10_000,
    NominalResistance:   10_000,
    NominalTemperatureC: 25,
    Beta:                3950,
    Position:            ntc.ThermistorLowSide,
  }),
  Metadata: map[string]string{"unit": "celsius"},
}
```

`ThermistorLowSide` means `Vref -- fixed -- ADC -- NTC -- ground`;
`ThermistorHighSide` means `Vref -- NTC -- ADC -- fixed -- ground`. The factory
assumes the divider supply is the ADC reference, so the measurement is
ratiometric. Fixed parameters are checked when `Beta` is called. Raw endpoint
codes (`0` and `ADCMax`) return a decode error because they imply zero or
infinite thermistor resistance.

By default, the register name is scoped by the device instance name when
published to the Registry: instance `kitchen` + register `temperature` →
`kitchen.temperature`. This keeps names distinct across devices that share one
device type.

An instance may replace selected defaults with arbitrary complete Registry
names through `inventory.RegistryNames`, a defined `map[uint16]string` type.
Keys are permanent register tags rather than driver names, so a mapping remains
attached to the same wire register if the driver-facing name changes. Omitted
tags retain the default name; a mapping replaces the default rather than
publishing an alias:

```go
inventory.Instance{
  Name: "ssr5a",
  Type: ssr5a.Type(config),
  RegistryNames: inventory.RegistryNames{
    ssr5a.RegChannel1: "zones.kitchen.valves.radiator",
  },
}
```

Remapping changes only the Registry-facing name. The original register name,
tag, type, conversion, access mode, polling, and wire `GET`/`SET` identity are
unchanged. Inventory validation rejects mappings with an unknown tag or empty
destination and rejects duplicate final Registry names across the complete
inventory, including collisions between mapped and default names.

### 11.4 Inventory

A deployment is an `Inventory`: a list of `Instance`s, each binding one physical
device to its identity and type. A device type may be instantiated any number of
times.

**Instance**

| Field         | Type             | Description                                                       |
|---------------|------------------|-------------------------------------------------------------------|
| name          | string           | Device name, unique within the inventory; scopes default register names |
| disabled      | bool             | `Disabled: true` excludes the device from the hub; defaults to `false` (enabled) |
| address       | [4]byte          | Random, nonzero RF address; unique within the inventory (§3)      |
| key           | [16]byte         | XTEA shared key (§5)                                              |
| channel       | Channel          | RF channel (number + spread factor) the device uses (§2); declared once and shared across instances |
| type          | DeviceType       | The device's register table (§11.2)                               |
| registryNames | `RegistryNames`  | Optional register-tag → complete Registry-name replacements       |
| config        | any              | Device-type-specific configuration baked into the firmware image  |

A `Channel` bundles a required, unique `Name`, the raw RF `Number` (0..83), and
the `SpreadFactor` every node on it uses. A dongle transmits one factor at a
time; inventory validation rejects nodes that assign different factors to the
same channel. The zero `SpreadFactor` is the highest-range S8.

The host validates the inventory at startup: tags are unique and non-zero within
each device type, instance names and nonzero addresses are unique, each channel
uses a single spreading factor, and every resolved Registry name is non-empty,
unambiguous, and unique.

`Disabled` is a host hub setting, not a firmware setting. Disabled entries are
still validated and remain available to `node` commands, but the hub neither
communicates with them over RF nor publishes their regular or diagnostic
registers. A channel containing only disabled devices uses no radio. See the
[host documentation](site/README.md#disabling-a-device-in-the-hub) for details.

### 11.5 Node Identity

`address` (§3) and `key` (§5) are **not** part of any device type. They are
per-device and the key is secret, so they are **baked into the firmware image** for
one specific device, together with the device's RF channel, spread factor and
config. The host generates a small Go file that supplies these values to the
firmware's `Run` entry point — `bleriot node build` writes it as part of
building, and `bleriot node gen` emits the same source to stdout; there is no
provisioning page in flash. `node new` generates the address and key locally
without contacting a device; `node gen` looks the device up in the inventory
(by name, or the sole instance) and bakes those stored values in alongside the
channel and config.

The identity and per-device online timeout travel as a `node.Provisioning` value
(address, key, channel, spread factor, online timeout) alongside the device
type's `Config`. The generated `main()` starts the hardware watchdog (§12.3) and
then calls the board module's `Run(prov, cfg)`. Everything else is hand-written
firmware.

### 11.6 Worked Example

A `bob` device type, authored in Go (tags hand-assigned, permanent):

```go
inventory.DeviceType{
    Name: "bob",
    Chip: puya.PY32F030x8,
    Registers: []inventory.Register{
        {Tag: 1, Name: "led", Type: inventory.TypeInt},
        {Tag: 3, Name: "gpio", Type: inventory.TypeInt, ReadOnly: true},
    },
}
```

Tag 2 was previously assigned and remains retired; permanent register tags are
not reused when a register is removed.

A site inventory instantiates it per physical device:

```go
inventory.Inventory{
    {
        Name:    "bob",
      Address: [4]byte{ /* random address generated by new */ },
        Key:     [16]byte{ /* XTEA key */ },
        Channel: inventory.Channel{Name: "far", Number: 37},
        Type:    bob.Type(),
        Config:  bob.Config{DefaultLedPeriod: 500},
    },
}
```

The host uses `bob`'s stored address, maps each register's tag to its wire REG,
and publishes `bob.led` and `bob.gpio` to the Registry. Two instances of the
same type coexist because their *names* differ; the wire never sees the
instance concept.

### 11.7 Onboarding and Build Workflow

1. **Onboard.** Run `bleriot node new`: the host generates a random nonzero address and XTEA
  key and prints a paste-ready `Instance{}` stub without contacting hardware.
  Fill in the name, channel, type and config, and commit it to inventory.
2. **Build + flash.** Run `bleriot node build --name <name> --flash`, or from a
  Go site binary use `go run . node build --name <name> --flash` (omit `--name`
  when the inventory has one node). The host generates a private Go entry point
  that bakes the node identity and config into the image, then builds the board
  runtime and flashes it over SWD. Add `--rtt` to attach after flashing and
  `--disassembly` to write a disassembly from the same build. (`node gen` emits
  the generated source to stdout for inspection.)
3. **Run.** Run `hub`: the host builds register descriptors only for enabled
  inventory devices and bridges their registers to the Registry.

Adding or updating a device is an edit to the inventory **source**, type-checked
by the Go compiler — there are no JSON files to hand-edit and no descriptor pool
to keep in sync.

---

## 12. Firmware Runtime Interfaces

### 12.1 Radio

Firmware uses a packet radio with these operations:

```text
Send(dst [4]byte, payload []byte) error
Receive(buf []byte) (n int, ok bool)
```

`Send` sets the destination sync word and transmits one complete packet.
`Receive` is non-blocking and copies at most one available packet. The firmware
configures channel, spread factor, and its receive address before constructing
the node runtime.

The host engine uses `Send`, an asynchronous stream of complete received
13-byte packets, and `ReplyGuard() time.Duration`. A host adapter may poll a
physical dongle internally, but it presents complete packets to the engine. The
protocol layer assumes no underlying host transport beyond this contract.

### 12.2 Polling and Connection Status

Firmware constructs a `node.Node` and repeatedly calls either `Poll` or
`PollWithStatus`. Both methods process at most one waiting packet per call.
`PollWithStatus` calls `Poll` once and then returns:

```go
online, led, changed := n.PollWithStatus()
```

`online` starts false. Every complete packet that `Poll` successfully decodes
refreshes the per-device online deadline; malformed packets and unsupported
packet versions do not. The timeout is provisioned on the device and defaults
to 10 seconds. The value remains true before that deadline and becomes false
exactly that long after the last successfully decoded packet.

`led` is a hardware-neutral heartbeat output. Its one-second cycle starts with
the first `PollWithStatus` call: true for 200 ms, then false for 800 ms. The
heartbeat runs independently of `online`, allowing firmware to combine it with
other LED policy. For example, the Bob firmware drives its red status LED with
`!online && led`, producing a short pulse only while offline.

`changed` is true on the first call so firmware can initialize its outputs. On
later calls it is true only when the returned `online` or `led` value differs
from the preceding `PollWithStatus` result. No callback, timer goroutine, or
hardware pin is owned by the runtime; firmware must call `PollWithStatus`
frequently enough to observe the heartbeat edges it intends to display.

### 12.3 Hardware Watchdog

The hardware watchdog resets the MCU when the firmware hangs. A panic, a
HardFault, or a full heap also stops the firmware in an endless loop. Without a
watchdog, the outputs then keep their last state until a power cycle.

The generated `main()` starts the watchdog before it calls the board firmware.
Each `Poll` or `PollWithStatus` call feeds it, with or without a received packet.
Thus a node does not reset when the hub is offline.

The time between two feeds must not be more than 5 seconds (`watchdog.Timeout`).
The same limit applies from the start of `main()` to the first `Poll`. The
watchdog clock of an MCU is not accurate. On PY32, the actual limit can be from
4 to 6.5 seconds. Only a reset stops the watchdog.

Obey these rules in board firmware:

- Call `Poll` continuously from the main loop.
- Call `watchdog.Feed()` during an operation that can take more than 4 seconds.
- Make sure that the outputs are safe after a reset. An endless loop after a
  fatal error also causes a reset.

The watchdog monitors only the goroutine that calls `Poll`. It does not find a
different goroutine that is blocked.

The [`node/watchdog`](node/watchdog) package uses the `machine/watchdog` package
of TinyGo. If TinyGo has no watchdog driver for the MCU, the firmware operates
without a watchdog and prints `watchdog: not supported on this MCU` at startup.
TinyGo 0.45.0 has no watchdog driver for PY32. After a watchdog reset, the
firmware prints `watchdog: restarted after a hang`.

The watchdog also counts while a debugger stops the CPU. Before you use
breakpoints on a PY32F002A, PY32F003, or PY32F030, stop the watchdog clock in GDB:

```gdb
set {unsigned int}0x40015808 = 0x1000
```

The MCU keeps this setting until you remove the power.
