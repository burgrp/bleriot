# MCP2210 USB RF dongle

![MCP2210 dongle board](board.png)

This dongle connects a PAN2110 radio to a Linux host through an MCP2210 USB-to-SPI bridge.
The MCP2210 runs its factory bridge firmware.
There is no user-built radio application to flash onto this board.

The host runs the radio register operations, packet codec, encryption, retries,
channel scheduling, and Registry integration.
The dongle does not interpret BleRiot register operations or hold the host's node keys.
The [PY32F403 variant](../py32f403/README.md) instead runs radio operations locally
and exchanges complete packets through USB bulk endpoints.

## Hardware

The [schematic](board/dongle-mcp2210.kicad_sch) defines these connections.
Pad numbers refer to the MCP2210 SSOP-20 package, U3.

| Function | MCP2210 signal | Pad | Connection |
|---|---|---:|---|
| Radio chip select | GP0 | 5 | PAN2110 CSN; active low. |
| Radio clock | SCK | 11 | PAN2110 SCK. |
| Radio data | MOSI and MISO | 9 and 13 | Both join the PAN2110 bidirectional DATA net. |
| Red LED | GP1 | 6 | Active high through a 330-ohm resistor. |
| Green LED | GP2 | 7 | Active high through a 330-ohm resistor. |
| USB D- | D- | 18 | USB connector D-. |
| USB D+ | D+ | 19 | USB connector D+. |

GP3 through GP8 are not connected in this schematic.
There is no separate radio packet-ready signal wired to the host bridge.
The host therefore polls the radio.

Y1 is the radio's 16 MHz crystal.
Y2 is the MCP2210's 12 MHz crystal.
The PY32 board's unpopulated-Y2 option does not describe this circuit.
The schematic supplies the bridge and radio from the XC6206P332MR 3.3 V rail.
USB VBUS supplies the regulator.

The DATA connection joins MOSI and MISO directly.
This describes the existing board, not a general four-wire SPI wiring recommendation.
Electrical drive-contention and timing margins have not been qualified.
Successful packet tests do not establish those margins.

## Transport design

```text
Linux hub and PAN211x driver
         |
         | 64-byte USB HID commands and responses
         v
      MCP2210
         |
         | SPI mode 0, 1 MHz; GP0 controls chip select
         v
      PAN2110
         |
         | BleRiot RF packets, S8 or S2
         v
       RF nodes
```

The [Linux driver](../../lib/site/mcp2210) (`bleriot-mcp2210`) uses `/dev/hidraw*`.
It does not need libusb.
The [radio adapter](../../lib/site/src/radio/mcpdongle) implements the common
`radio::Dongle` trait.

The host configures GP0 as chip select and GP1/GP2 as LED outputs when it opens
the radio adapter. The LEDs start low.
The default SPI clock is 1 MHz in mode 0.
Chip select stays low for each complete SPI register transaction.

All radio initialization, calibration, transmit polling, and RX switching run
through host-driven register accesses.
Even an empty receive poll requires USB traffic.
LED updates share the same USB lock and can add HID transfers.

After transmitting, the host must return the half-duplex radio to RX.
The MCP2210 adapter advertises a 20 ms reply guard for both S8 and S2.
The hub encodes that guard in its request; the node waits before replying.
This is not a USB transfer timeout or a throughput guarantee.

The hub uses the live dongle's guard on each attempt.
A PY32 dongle advertises 1 ms instead.
Channel registration still validates the largest supported guard.
The host rejects a replacement that needs more time than the encoded request permits.

## LEDs

Both LEDs are active high and are controlled by host GPIO commands.

| LED | MCP2210 pin | Behavior |
|---|---|---|
| Red | GP1 | Triggered by each send call, including an unsuccessful send. |
| Green | GP2 | Triggered after a received packet without a transport error. |

The target hold time is 100 ms.
Another event restarts the corresponding timer.
USB scheduling and lock contention can delay LED updates.
Closing the adapter stops the timers and turns both LEDs off.
Neither LED is a connection indicator, a latched error alarm, or proof of RF delivery.

## USB identifiers and selectors

The driver matches the stock MCP2210 identifiers:

| Field | Value |
|---|---|
| Vendor ID | `0x04d8` |
| Product ID | `0x00de` |
| Linux interface | `/dev/hidraw*` |

The hub discovers connected dongles through sysfs.
It prefers USB serial strings as stable selectors.
If a serial is absent, discovery uses the current hidraw path.
That path can change after reconnecting.

The direct driver accepts a USB serial or a `/dev/hidraw*` path.
Verify that an explicit path belongs to an MCP2210 before opening it.
Hardware tests add the `mcp2210:` scheme:

```text
mcp2210:SERIAL_1
mcp2210:/dev/hidraw3
```

The hub assigns free dongles to inventory channels automatically.
Each dongle serves one channel and spreading factor at a time.
The hub can start without a dongle and retry discovery when hardware appears.

## HID and radio packet formats

The HID command and response size is 64 bytes.
Linux hidraw writes prepend report ID zero, so the write buffer is 65 bytes.
Reads return the 64-byte response without that prefix.
These sizes describe the USB bridge protocol, not the RF packet length.

The host uses these MCP2210 commands:

| Opcode | Operation |
|---|---|
| `0x21` | Configure current chip and GPIO settings. |
| `0x30` | Set GPIO output values. |
| `0x40` | Configure SPI parameters and transaction length. |
| `0x42` | Transfer SPI bytes or collect an in-progress transfer. |

One SPI transfer carries at most 60 data bytes.
Changing its length requires an additional SPI-settings command.
An in-progress response can require further HID exchanges.
The driver bounds command waits and no-progress polling.
It reports a busy bus, stalled transfer, timeout, or malformed response as an error.

For the PAN2110 register protocol, the first SPI byte is `register << 1` for reads
or `(register << 1) | 1` for writes.
Data bytes follow under the same chip-select assertion.
The [register adapter](../../lib/site/src/radio/mcpdongle/registers.rs) defines those transactions.

BleRiot RF packets remain 13 bytes.
Channels are 0 through 83; S8 favors range and S2 reduces on-air time.
These are raw RF channel numbers, not standard BLE logical channels.
Both endpoints must use compatible radio configuration.
See the [protocol specification](../../lib/README.md) for addressing, encryption,
packet fields, and register semantics.
The PY32 dongle's framed USB protocol does not apply to the MCP2210.

## Host setup

There is no firmware build, pyOCD pack, or application flash step for this variant.
The host configures the bridge and radio when it opens the adapter.
The shipped driver does not program the MCP2210's nonvolatile settings.

From the repository root, install the [udev rule](99-bleriot-mcp2210.rules):

```sh
sudo cp dongle/mcp2210/99-bleriot-mcp2210.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=hidraw --action=change
```

After installing the rule, replug the dongle.
The rule grants access to the local desktop user and the `plugdev` group.
If access still fails, check group membership with `id`.
Group changes require a new login session.

Inspect the USB identity and serial:

```sh
lsusb -d 04d8:00de -v
```

Run the reference hub against an existing local Registry service:

```sh
cargo run -p bob-dev -- hub --registry http://localhost:8080
```

This example uses the reference inventory.
For a deployment, use its own inventory, addresses, keys, channels, and Registry URL.
See [host setup and diagnostics](../../lib/site/README.md) for hub options and
supervised reconnection.

## Software tests

From the repository root, run:

```sh
cargo test -p bleriot-mcp2210 -p bleriot-site
```

These tests cover HID command construction, SPI response handling, transfer
progress, register transactions, transport errors, and radio supervision.
They use test doubles and do not verify physical USB or RF timing.

For two-dongle RF tests, run these commands from the repository root.
Replace the sample serials with the actual selectors:

```sh
make functest DONGLE_HUB=mcp2210:SERIAL_1 DONGLE_NODE=mcp2210:SERIAL_2
make bench DONGLE_HUB=mcp2210:SERIAL_1 DONGLE_NODE=mcp2210:SERIAL_2
```

For a mixed pair, replace one selector with `py32:SERIAL`.
Repeat with the hub and node selectors exchanged.
Use the [PY32 MCU-derived serial](../py32f403/README.md#usb-identifiers) when selecting that dongle.

Both spreading factors run automatically.
The hardware-test harness waits until the emulated node finishes its send
before it starts the next request.
A fast PY32 hub can receive a reply before an MCP2210 peer finishes returning to RX.
Without that test-only wait, the next request can arrive too early.
The production hub does not add this wait.
Benchmarks report `ms/op`, `retries/op`, and `timeouts/op`.

## Hardware validation

The results in this section were measured with the Go host implementation,
before the port to Rust. The Rust host has not been validated on hardware yet;
repeat the functional tests and benchmarks above to validate it.

On 2026-12-01, a mixed MCP2210/PY32 pair passed GET, SET, unknown-register NULL,
and clear-value tests for S8 and S2.
Each dongle served as hub in a separate run.
Both arrangements also passed with Go's race detector.

### Same-type measurements (2026-12-02)

Both same-type pairs passed the same S8/S2 functional tests.
The benchmarks used the same host and USB hub, with one active pair at a time.
Each cell is the mean of three runs of 50 transactions, including retries:

| Hub | Node | GET S8 | GET S2 | SET S8 | SET S2 |
|---|---|---:|---:|---:|---:|
| MCP2210 | MCP2210 | 160.08 ms | 156.57 ms | 159.60 ms | 170.54 ms |
| PY32 | PY32 | 6.40 ms | 4.37 ms | 6.39 ms | 11.24 ms |

Each pair completed 600 measured transactions without a final failure.
MCP2210 required three retries; PY32 required two.
All retries occurred in S2 SET benchmarks.
The response timeout was 500 ms per attempt, with up to three retransmissions.
Both pairs used the same test-peer pacing and ran without the race detector.

The PY32 pair was about 15 through 36 times faster for these retry-inclusive means.
They measure the complete host/RF transaction, not USB bandwidth alone.
See the [full method and repeat command](../py32f403/README.md#same-type-measurements-2026-12-02)
for channels, sample counts, per-run observations, and measurement limits.

### Remaining validation

Remaining checks include electrical DATA turnaround, timing margins, sustained
traffic, and unplug/replug behavior.
RF tests do not establish environmental or electrical qualification.

## Licenses

Host software uses the [MIT license](../../LICENSE).
Hardware designs use [CC-BY-SA-4.0](../../LICENSE-HARDWARE).
Third-party dependencies and the bridge's factory firmware retain their original terms.
