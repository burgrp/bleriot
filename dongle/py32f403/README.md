# PY32F403 USB RF dongle

![PY32F403 dongle board](board.png)

This dongle uses native USB bulk transfers to control a PAN2110 radio.
The TinyGo firmware runs all radio register operations on the PY32F403.
The host sends and receives complete BleRiot packets.
The [MCP2210 variant](../mcp2210/README.md) instead runs radio operations on the host through USB HID.

The dongle does not store node keys or interpret encrypted register operations.
The host retains inventory, encryption, transaction ownership, retries, and
Registry integration.

## Hardware

The [schematic](board/dongle-py32f403.kicad_sch) defines these connections:

| Function | MCU pin | Connection |
|---|---|---|
| Radio chip select | PA4 | PAN2110 CSN; active low. |
| Radio clock | PA5 | PAN2110 SCK. |
| Radio data | PA6 | PAN2110 bidirectional DATA. PA7 is not connected. |
| USB D- | PA11 | USB connector D-. |
| USB D+ | PA12 | USB connector D+. |
| Green LED | PB6 | Receive activity; active high. |
| Red LED | PB7 | Transmit activity or error; active high. |
| SWD data | PA13 | Debug connector DIO. |
| SWD clock | PA14 | Debug connector CLK. |

The 12 MHz MCU crystal Y2 is optional and is not populated by default.
The radio uses its separate 16 MHz crystal Y1.
The board target uses the internal 8 MHz RC oscillator and PLL for a nominal
72 MHz CPU clock.
USB uses the separate internal 48 MHz oscillator, HSI48.
The clock calibration controller synchronizes HSI48 to USB start-of-frame packets.
The CPU clock is not synchronized to USB.
USB operates at full speed, 12 Mb/s. This is not USB high speed.

The firmware uses the existing three-wire bit-bang SPI driver.
It releases DATA before the last falling clock edge of a read command.
The schematic connects DATA to PA6, not the hardware SPI MOSI pin PA7.
The firmware polls the radio locally because no radio interrupt pin is connected.

The schematic identifies the MCU as `PY32F403C1xT6`.
The default target reserves 128 KiB flash and 64 KiB RAM.
These limits fit the C1B, C1C, and C1D variants.
Before changing the target or flash settings, confirm the fitted variant.

BOOT0 is unconnected in the current schematic.
Verify boot selection on the fitted board.
The debug connector has no reset pin.

Primary references:

- PY32F403 Datasheet Rev1.3: Table 1-1, USB section 2.26, Table 3-3,
  memory Table 4-1, and ordering section 7.
- PY32F403 Reference Manual v1.2: clock chapter 5, USB chapter 23, and clock
  calibration chapter 28.
- PAN211x Reference Manual v1.6: three-wire SPI timing.

## Transport design

The device exposes interface 0 with class `0xff`, subclass `0x42`, and protocol 1.
Bulk OUT endpoint `0x01` accepts commands.
Bulk IN endpoint `0x82` returns command completions and received packets.
Both endpoints have a maximum packet size of 64 bytes.

The USB peripheral shares a FIFO between directions of each physical endpoint.
The two bulk directions therefore use different endpoint numbers.
The firmware retains an OUT packet until its command completes.
USB NAK supplies backpressure while the MCU processes the command.

Each transmit uses one bulk OUT command and one completion.
The MCU waits for RF transmission, switches the radio back to RX, then reports
completion. Received packets arrive as asynchronous bulk IN events.
The host does not poll radio registers through USB.
Receive notifications wake the host adapter without waiting for its polling timer.

The advertised reply guard is 1 ms.
The MCP2210 driver retains its 20 ms guard.
The host selects the live dongle's guard on each attempt.
It rejects a replacement that needs more time than the encoded request permits.
Channel registration still validates the maximum supported guard.

Hardware tests must confirm that 1 ms covers the MCU's TX-to-RX switch.
This is an initial setting, not a measured RF turnaround guarantee.

## LEDs

The firmware drives both active-high LEDs locally, without USB GPIO commands.
Both LEDs start off.

| LED | Pin | Behavior |
|---|---|---|
| Red | PB7 | On during transmission. A command, radio, or queue error leaves it on. |
| Green | PB6 | Receive activity. Each queued packet extends a nominal 10 ms pulse. |

A successful command clears red, including HELLO.
Red is therefore not a persistent fault alarm.
The main loop turns green off after its deadline.
Blocking work or USB deconfiguration can extend the pulse.
Neither LED is a USB connection indicator or proof of a completed register operation.

## USB identifiers

The requested identifiers are VID `0x1209` and PID `0x7071`.
The pid.codes owner is `drake.cz`, Drake Consulting s.r.o.
The [allocation request](https://github.com/pidcodes/pidcodes.github.com/pull/1414)
is still open.
Do not distribute devices before approval.
PID 7070 remains assigned to the separate USB-to-I2C bridge.

The product string is `BleRiot PY32F403`.
The serial contains all 96 bits of the MCU's factory unique ID.
TinyGo reads three aligned 32-bit words from `0x1fff5800`, following Puya's
[`LL_GetUID_Word`](https://github.com/OpenPuya/PY32F4xx_Firmware/blob/982757404a416dd1e0fde921750d61167aed09ee/Drivers/PY32F403_HAL_Driver/Inc/py32f403_ll_utils.h#L151-L159).
It caches the UID before clock setup and exposes it through `machine.DeviceID()`.
The firmware encodes it as 24 uppercase hexadecimal characters in memory-byte order,
without hashing or truncation.
Each word contributes its least-significant byte first.
The serial therefore remains unchanged across firmware updates.

Direct UID reads after clock setup returned zeros on the tested device.
Use the early cached ID, not direct reads from application code.
SWD reads of the UID region also returned zeros on the tested probe setup.
An all-zero or erased UID stops USB initialization and lights the red LED.
The firmware does not substitute a random or shared serial.

The hub uses the serial as a stable selector across reconnects.
Direct tests can also use `/dev/bus/usb/BBB/DDD` paths, which can change after reconnecting.
The host checks the identifiers, product, interface, endpoint layout, and protocol
handshake before configuring the radio.

## Packet format

Each USB packet contains exactly one frame. Frames are not padded.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 2 | Magic: ASCII `BR`. |
| 2 | 1 | Protocol version: 1. |
| 3 | 1 | Command or event kind. |
| 4 | 2 | Sequence number, little-endian. |
| 6 | 1 | Payload length, 0 through 56. |
| 7 | 1 | Status. Requests use 0. |
| 8 | 0..56 | Payload. |

Command sequences are nonzero. Completion kinds equal the request kind OR `0x80`.
Events use sequence 0. The host starts each connection with a random sequence.
It matches completions by both sequence and kind.

| Kind | Value | Request payload | Successful response |
|---|---:|---|---|
| HELLO | `0x01` | Empty. | `PY32`, packet length 13, guard milliseconds 1: six bytes. |
| CONFIGURE | `0x02` | Channel, spreading factor, four-byte receive address: six bytes. | Empty. |
| TRANSMIT | `0x03` | Four-byte destination plus 13-byte RF packet: 17 bytes. | Empty, after RX is ready. |
| RECEIVED | `0x40` | Device event: 13-byte RF packet. | Not applicable. |
| FAULT | `0x41` | Device event: empty payload and nonzero status. | Not applicable. |

Channels are 0 through 83. Spreading factors are 0 for S8 and 1 for S2.
Receive addresses must be nonzero.

| Status | Meaning |
|---:|---|
| 0 | Success. |
| 1 | Invalid command. |
| 2 | Radio failure. |
| 3 | Radio not configured. |
| 4 | Receive queue overflow. |
| 5 | Unsupported protocol version. |

A malformed frame produces a FAULT event.
A failed radio operation stops traffic until CONFIGURE succeeds.
Queue overflow is an explicit fault, not a silent packet drop.

HELLO starts a new radio session.
CONFIGURE clears queued receive events and runs radio initialization.
USB reset or reconfiguration invalidates queued work through a generation counter.
A reset during radio calibration cannot send a completion into the next session.

The host [codec](../../lib/shared/src/dongle.rs) defines the wire format.
The firmware uses the Go version of the same codec.

## Build and flash

The firmware is not ported to Rust yet, because the Rust HAL does not support
the PY32F403. It still imports the Go packages `shared/config`, `shared/dongle`,
and `shared/protocol` of the `lib` module. The Rust port removed that Go code
from this repository, and [fw/go.mod](fw/go.mod) still replaces the module with
`../../../lib`. To build the firmware, use commit `ed680db791cd` or earlier, or remove
the `replace` directive to use a published `lib` module version.

The board definition is [fw/target.json](fw/target.json) in this
repository. Firmware defines its pins and USB identity.
TinyGo supplies only the generic PY32F403 port.
Use the native USB support from the
[TinyGo support branch](https://github.com/burgrp/tinygo/tree/feat/py32f403-usb).
Keep `TINYGOROOT` pointed at that checkout.
The [clock/timer](https://github.com/tinygo-org/tinygo/pull/6719) and
[USB](https://github.com/tinygo-org/tinygo/pull/6716) changes are under upstream review.
Do not assume that a standard TinyGo release contains this support.

From the repository root, run:

```sh
cd dongle/py32f403/fw
make test
make build
```

The Makefile passes `-target ./target.json`.
This selects the board's USB, internal RC clock, and timer profiles.
Use TinyGo support that includes the `py32f403_hsi_72mhz` profile and HSI48 USB
synchronization. The older external-crystal profile cannot start with Y2 absent.
The compiler must also provide PY32F403 `machine.DeviceID()` with early UID caching.
The build writes `image.elf` and reports flash and RAM use.
The board target uses no scheduler and a leaking heap.
The compiled steady-state TX/RX path has no reported heap allocations.
Driver and USB initialization allocate once.
Do not add per-packet allocations without changing that memory policy.

The runtime reserves TIM2 for microsecond timing.
This is the selected timer's nominal resolution, not a measured timing accuracy.
Do not mask interrupts for 65.536 ms or longer.

Before flashing, connect a compatible SWD probe.
Install the vendor pack:

```sh
pyocd pack install PY32F403
make flash
```

The default pyOCD target is `py32f403xb`.
Select `PYOC_TARGET` explicitly if the fitted device requires another target.
Flashing through the WCH-Link probe was verified on the assembled board.

## Software tests

From the repository root, run the firmware checks:

```sh
make -C dongle/py32f403/fw test build
```

The firmware tests cover configuration, packet transmission, invalid commands,
radio failures, malformed frames, and lossless UID serial formatting.
Serial tests also reject all-zero and erased identifiers.
The build checks the board target and TinyGo-only USB code.
It does not execute the firmware on hardware.

Run the host transport tests separately from the repository root:

```sh
cargo test -p bleriot-shared -p bleriot-py32dongle -p bleriot-site
```

These tests cover frame validation, USB descriptors, command completion, receive
events, queue overflow, concurrent USB shutdown, reconnection, and safe reply guards.
They use test doubles and do not verify physical USB or RF timing.

## Host access and verification

Install the [udev rule](99-bleriot-py32.rules):

```sh
sudo cp dongle/py32f403/99-bleriot-py32.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=usb --action=change
```

These commands assume the repository root.
After installing the rule, replug the dongle.
The hub automatically discovers PY32 dongles and prefers them to MCP2210 dongles.
Each dongle serves one inventory channel.

For two-dongle RF tests, replace the sample serials with the actual serials:

```sh
make functest DONGLE_HUB=py32:SERIAL_1 DONGLE_NODE=py32:SERIAL_2
make bench DONGLE_HUB=py32:SERIAL_1 DONGLE_NODE=py32:SERIAL_2
```

The tests cover S8 and S2. Mixed PY32/MCP2210 pairs are also supported.
The test harness waits until the emulated node finishes its send call before
starting the next request.
An MCP2210 peer can remain busy with USB transfers after its RF reply arrives.
Without that test-only pacing, a fast hub can send the next request before the
MCP2210 peer returns to RX.
The production hub does not add this wait.
Benchmarks report `retries/op` and `timeouts/op` alongside transaction latency.

## Hardware validation

The results in this section were measured with the Go host implementation,
before the port to Rust. The Rust host has not been validated on hardware yet;
repeat the functional tests and benchmarks to validate it.

Use the [same-type measurements](#same-type-measurements-2026-12-02) to compare dongle performance.

The following checks define the bring-up scope.
The results below cover only part of this list.

1. Confirm the fitted MCU.
2. Verify clock startup and USB attachment.
3. Verify the `1209:7071` descriptors and both bulk endpoints.
4. Confirm TX-to-RX turnaround remains below the advertised 1 ms guard.
5. Compare GET/SET latency with MCP2210 under the same RF conditions.
6. Test unplug/replug.
7. Test USB reset during calibration.
8. Test endpoint halt recovery.
9. Run sustained traffic.
10. Check queue faults, retries, and memory use.

Hardware checks on 2026-12-01 used the default board without Y2:

- The firmware started from internal RC clocks and enumerated as `1209:7071`.
- The host read both 64-byte bulk endpoint descriptors.
- Ten HELLO/CONFIGURE cycles passed while alternating S8 and S2.
- The clock calibration controller reported successful USB synchronization without
  an active calibration error.
- No RF packets were transmitted during these USB-only checks.

The mixed PY32/MCP2210 pair then passed GET, SET, unknown-register NULL, and
clear-value tests in both hub/node arrangements, for S8 and S2.
Both arrangements also passed with Go's race detector.
USB shutdown now waits for active bulk transfers before closing the device handle.

### Same-type measurements (2026-12-02)

Both same-type pairs passed GET, SET, unknown-register NULL, and clear-value
functional tests for S8 and S2.
The benchmarks used the same host and USB hub, with one active pair at a time.

| Setting | Value |
|---|---|
| Host | Linux amd64, AMD Ryzen 5 PRO 4650U, Go 1.26.3. |
| Operations | GET and SET through the host engine and host-side node emulator. |
| Radio | S8 on raw channel 37; S2 on raw channel 38. |
| Samples | Three runs of 50 transactions per operation and spreading factor. |
| Response timeout | 500 ms per attempt. |
| Retransmissions | Up to three after the initial attempt. |
| Peer pacing | Wait for the emulated node's Send call before the next request. |
| Race detector | Disabled for both benchmark runs. |

Each cell below is the mean across 150 measured transactions, including retries:

| Hub | Node | GET S8 | GET S2 | SET S8 | SET S2 |
|---|---|---:|---:|---:|---:|
| MCP2210 | MCP2210 | 160.08 ms | 156.57 ms | 159.60 ms | 170.54 ms |
| PY32 | PY32 | 6.40 ms | 4.37 ms | 6.39 ms | 11.24 ms |

Both pairs completed all measured transactions.
The PY32 pair was faster in every measured operation.

| Pair | Measured transactions | Attempt timeouts / retries | Final failures |
|---|---:|---:|---:|
| MCP2210 / MCP2210 | 600 | 3 / 3 | 0 |
| PY32 / PY32 | 600 | 2 / 2 | 0 |

All five retries occurred in S2 SET benchmarks.
PY32 S2 SET runs averaged 4.36, 14.64, and 14.70 ms per transaction.
The latter two runs each had one timeout.
Retry-free PY32 runs averaged 4.36 through 6.45 ms per transaction.

For these means, the PY32 pair was about 25 times faster for S8 GET/SET.
It was about 36 times faster for S2 GET and 15 times faster for S2 SET.
These ratios describe this end-to-end harness, not USB bandwidth alone.
The test-peer pacing remains included for both pairs.
Antenna spacing, orientation, and RF noise were not measured.
This short comparison does not establish sustained reliability or maximum throughput.

To repeat the same sample count, set the two selectors and run this command
three times from the repository root:

```sh
BLERIOT_DONGLE_HUB=mcp2210:SERIAL_1 BLERIOT_DONGLE_NODE=mcp2210:SERIAL_2 \
  BLERIOT_BENCH_ITERATIONS=50 cargo bench -p bleriot-site --features dongles --bench dongles
```

For the second pair, replace both `mcp2210:` selectors with `py32:` selectors.
Use the same antenna arrangement and benchmark settings.

### Remaining validation

TX-to-RX guard timing, sustained traffic, and environmental clock accuracy remain
unverified.
Earlier firmware used byte reads and reported an all-zero USB serial.
The corrected firmware uses aligned word reads for the factory UID.
The runtime captures those words before clock setup.
On the tested board, the USB serial matched all 96 bits captured by the MCU.
It remained unchanged after a software reset.
Host discovery and HELLO/CONFIGURE passed with the new serial for S8 and S2.

The checked Puya documents do not specify the D+ attach pull-up.
Puya's [starter kit (STK) example](https://github.com/OpenPuya/PY32F4xx_Firmware/blob/982757404a416dd1e0fde921750d61167aed09ee/Projects/PY32F403-STK/Applications/USB_Device/USBD_Virtual_COM_Port/Src/main.c#L72-L83)
enables USB clocks without configuring a pull-up.
Its board schematic was not available, so an external STK pull-up cannot be excluded.
USB attachment worked on the tested board, but these tests do not establish its
electrical characteristics.
Do not add an undocumented PHY write or assume that a GPIO pull-up is sufficient.

## Licenses

Firmware and host software use the [MIT license](../../LICENSE).
Hardware designs use [CC-BY-SA-4.0](../../LICENSE-HARDWARE).
Third-party dependencies retain their original licenses.
