# BleRiot — repository-wide make targets.
#
# All crates are in one Cargo workspace. Firmware builds go through the site
# binary of a device type, for example example/bob. This Makefile collects the
# targets that span crates or need special handling, such as the
# hardware-in-the-loop tests.

# USB radio dongle selectors used by the two-dongle functional tests. Each is a
# "scheme:selector" pair: "mcp2210:" or "py32:" plus a USB serial. These tests bypass the
# hub command's dynamic discovery: one dongle directly runs the hub radio and
# the other directly emulates a node, so their test roles are intentionally
# fixed.
DONGLE_HUB  ?= mcp2210:0001746423
DONGLE_NODE ?= mcp2210:0001744916

# Operations per benchmark measurement.
BENCH_ITERATIONS ?= 50

# functest runs the hardware-in-the-loop functional tests: the real hub engine
# and node runtime exchanging packets over the air across two USB radio dongles.
# The tests need the "dongles" feature. The dongles' device nodes are owned by
# the plugdev group (see dongle/mcp2210/99-bleriot-mcp2210.rules), so the tests
# run directly as the current user — no sudo needed.
functest:
	BLERIOT_DONGLE_HUB=$(DONGLE_HUB) BLERIOT_DONGLE_NODE=$(DONGLE_NODE) \
		cargo test -p bleriot-site --features dongles --test dongles -- --nocapture

# bench measures end-to-end transaction latency (GET/SET round trips) over the
# real RF link between the two dongles. Same gating as functest, also no sudo.
bench:
	BLERIOT_DONGLE_HUB=$(DONGLE_HUB) BLERIOT_DONGLE_NODE=$(DONGLE_NODE) \
		BLERIOT_BENCH_ITERATIONS=$(BENCH_ITERATIONS) \
		cargo bench -p bleriot-site --features dongles --bench dongles

# test runs every host test of the workspace, including the in-memory loopback
# test of the engine and the node runtime.
test:
	cargo test --workspace

# lint checks formatting and runs clippy on every target.
lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --features bleriot-site/dongles -- -D warnings

.PHONY: functest bench test lint
