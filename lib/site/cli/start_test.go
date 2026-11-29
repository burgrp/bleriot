package cli

import (
	"bytes"
	"context"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/burgrp/bleriot/lib/shared/config"
	"github.com/burgrp/bleriot/lib/shared/firmware"
	"github.com/burgrp/bleriot/lib/shared/inventory"
	"github.com/burgrp/bleriot/lib/shared/puya"
	"github.com/burgrp/bleriot/lib/site/bridge"
	"github.com/burgrp/bleriot/lib/site/engine"
	"github.com/burgrp/bleriot/lib/site/node"
	"github.com/burgrp/bleriot/lib/site/radio"
)

type bobConfig struct {
	DefaultRedPeriod   uint32
	DefaultGreenPeriod uint32
}

func sampleType() inventory.DeviceType {
	return inventory.DeviceType{
		Name: "bob",
		Chip: puya.PY32F030x8,
		Firmware: firmware.Manifest{
			Package: "example.com/acme/board/fw",
		},
		Registers: []inventory.Register{
			{Tag: 1, Name: "green", Type: inventory.TypeInt},
			{Tag: 2, Name: "red", Type: inventory.TypeInt},
		},
	}
}

func sampleInstance() inventory.Instance {
	return inventory.Instance{
		Name:    "kitchen",
		Address: [config.AddrLen]byte{1, 2, 3, 4},
		Key:     [config.KeyLen]byte{0xAA, 0xBB, 0xCC, 0xDD},
		Channel: inventory.Channel{Name: "near", Number: 37, SpreadFactor: config.SpreadFactorS2},
		Type:    sampleType(),
		Config:  bobConfig{DefaultRedPeriod: 500, DefaultGreenPeriod: 100},
	}
}

func discardLogger() *slog.Logger {
	return slog.New(slog.NewTextHandler(io.Discard, nil))
}

func TestHubSweepIntervalFlag(t *testing.T) {
	cmd := newHubCmd(inventory.Inventory{sampleInstance()})
	flag := cmd.Flags().Lookup("sweep-interval")
	if flag == nil {
		t.Fatal("missing --sweep-interval flag")
	}
	if flag.DefValue != bridge.DefaultSweepInterval.String() {
		t.Fatalf("--sweep-interval default = %q, want %q", flag.DefValue, bridge.DefaultSweepInterval)
	}
	if err := cmd.Flags().Set("sweep-interval", "250ms"); err != nil {
		t.Fatalf("set --sweep-interval: %v", err)
	}
	if got := flag.Value.String(); got != "250ms" {
		t.Fatalf("--sweep-interval = %q, want 250ms", got)
	}
}

func TestHubRetriesFlagAndValidation(t *testing.T) {
	cmd := newHubCmd(inventory.Inventory{sampleInstance()})
	flag := cmd.Flags().Lookup("retries")
	if flag == nil {
		t.Fatal("missing --retries flag")
	}
	if flag.DefValue != "3" {
		t.Fatalf("--retries default = %q, want 3", flag.DefValue)
	}
	if err := cmd.Flags().Set("retries", "0"); err != nil {
		t.Fatalf("set --retries=0: %v", err)
	}
	if got := flag.Value.String(); got != "0" {
		t.Fatalf("--retries = %q, want 0", got)
	}

	err := runHub(context.Background(), inventory.Inventory{sampleInstance()}, hubOptions{retries: -1}, discardLogger())
	if err == nil || !strings.Contains(err.Error(), "retries must be non-negative") {
		t.Fatalf("negative retries error = %v", err)
	}
}

func TestBuildNode(t *testing.T) {
	inst := sampleInstance()
	inst.RegistryNames = inventory.RegistryNames{1: "zones.kitchen.light.green"}

	n, err := buildNode(inst)
	if err != nil {
		t.Fatalf("buildNode: %v", err)
	}
	if n.Name != "kitchen" || n.Channel != 37 {
		t.Fatalf("node name/channel = %q/%d", n.Name, n.Channel)
	}
	if n.Address != inst.Address {
		t.Fatalf("node address mismatch")
	}
	if n.Key != inst.Key {
		t.Fatalf("node key mismatch")
	}
	if r, ok := n.ByID(1); !ok || r.Name != "green" || r.RegistryName != "zones.kitchen.light.green" {
		t.Fatalf("register tag 1 not mapped: %v %v", r, ok)
	}
	if r, ok := n.ByID(2); !ok || r.Name != "red" || r.RegistryName != "kitchen.red" {
		t.Fatalf("register tag 2 not mapped")
	}
	if inst.Type.Registers[0].Name != "green" {
		t.Fatalf("device type register mutated to %q", inst.Type.Registers[0].Name)
	}
}

func TestBuildNodesFromEnabledInventory(t *testing.T) {
	enabled := sampleInstance()
	disabled := sampleInstance()
	disabled.Name = "disabled"
	disabled.Address = [config.AddrLen]byte{0x99}
	disabled.Disabled = true
	other := sampleInstance()
	other.Name = "other"
	other.Address = [config.AddrLen]byte{0x98}
	eng := engine.New(engine.Options{Timeout: time.Second})

	nodes, err := buildNodes(inventory.Inventory{disabled, enabled, other}.Enabled(), eng)
	if err != nil {
		t.Fatalf("buildNodes: %v", err)
	}
	var names []string
	for _, n := range nodes {
		names = append(names, n.Name)
	}
	if !slices.Equal(names, []string{enabled.Name, other.Name}) {
		t.Fatalf("node names = %v, want [%s %s]", names, enabled.Name, other.Name)
	}
	if _, err := eng.Get(context.Background(), disabled.Address, 1); !errors.Is(err, engine.ErrUnknownNode) {
		t.Fatalf("disabled node GET error = %v, want unknown node", err)
	}
	if err := eng.Set(context.Background(), disabled.Address, 1, 1); !errors.Is(err, engine.ErrUnknownNode) {
		t.Fatalf("disabled node SET error = %v, want unknown node", err)
	}
	if _, err := eng.Get(context.Background(), enabled.Address, 1); !errors.Is(err, engine.ErrNoRadio) {
		t.Fatalf("enabled node GET error = %v, want registered node without radio", err)
	}
}

func TestRunHubDisabledChannels(t *testing.T) {
	for _, allDisabled := range []bool{false, true} {
		name := "mixed"
		if allDisabled {
			name = "all disabled"
		}
		t.Run(name, func(t *testing.T) {
			withFakeDongleType(t, nil)
			var guards []config.SpreadFactor
			dongleTypes[0].guard = func(sf config.SpreadFactor) time.Duration {
				guards = append(guards, sf)
				return time.Millisecond
			}
			enabled := sampleInstance()
			enabled.Disabled = allDisabled
			disabled := sampleInstance()
			disabled.Name = "disabled"
			disabled.Address = [config.AddrLen]byte{0x99}
			disabled.Channel = inventory.Channel{Name: "disabled", Number: 38}
			disabled.Disabled = true
			inv := inventory.Inventory{disabled, enabled}
			server := httptest.NewServer(http.NotFoundHandler())
			defer server.Close()
			ctx, cancel := context.WithCancel(context.Background())
			cancel()

			err := runHub(ctx, inv, hubOptions{
				registry: server.URL, hubAddress: "FFFFFF01",
				timeout: time.Second, ttl: 30 * time.Second,
			}, discardLogger())
			if err != nil {
				t.Fatalf("runHub: %v", err)
			}
			var want []config.SpreadFactor
			if !allDisabled {
				want = []config.SpreadFactor{enabled.Channel.SpreadFactor}
			}
			if !slices.Equal(guards, want) {
				t.Fatalf("radio channel spreading factors = %v, want %v", guards, want)
			}
			if len(inv) != 2 || inv[0].Name != disabled.Name || inv[1].Name != enabled.Name {
				t.Fatal("runHub modified the original inventory")
			}
		})
	}
}

func TestDescriptorForPreservesConversion(t *testing.T) {
	dt := sampleType()
	dt.Registers[0].Conversion = inventory.Conversion{
		Decode: func(raw int32) (any, error) { return int64(raw) + 10, nil },
		Encode: func(value any) (int32, error) { return int32(value.(int64)) - 10, nil },
	}

	desc, err := descriptorFor(dt)
	if err != nil {
		t.Fatal(err)
	}
	r, ok := desc.ByID(1)
	if !ok {
		t.Fatal("missing register 1")
	}
	if got, err := r.Conversion.Decode(5); err != nil || got != int64(15) {
		t.Fatalf("Decode(5) = %v, %v; want 15, nil", got, err)
	}
	if got, err := r.Conversion.Encode(int64(15)); err != nil || got != 5 {
		t.Fatalf("Encode(15) = %d, %v; want 5, nil", got, err)
	}
}

func TestDescriptorForPreservesReadOnly(t *testing.T) {
	dt := sampleType()
	dt.Registers[0].ReadOnly = true
	dt.Registers[0].Conversion = inventory.Conversion{
		Decode: func(raw int32) (any, error) { return int64(raw) + 10, nil },
	}

	desc, err := descriptorFor(dt)
	if err != nil {
		t.Fatal(err)
	}
	r, ok := desc.ByID(1)
	if !ok {
		t.Fatal("missing register 1")
	}
	if !r.ReadOnly {
		t.Fatal("register is writable, want read-only")
	}
	if r.Conversion.Encode != nil {
		t.Fatal("read-only register has an encoder")
	}
}

func TestRunNewPrintsStub(t *testing.T) {
	inv := inventory.Inventory{sampleInstance()}
	random := bytes.NewReader([]byte{
		0x10, 0x20, 0x30, 0x40, // address
		1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, // key
	})

	var buf bytes.Buffer
	if err := runNew(inv, random, &buf); err != nil {
		t.Fatalf("runNew: %v", err)
	}
	out := buf.String()
	if !strings.Contains(out, "Name:    \"TODO\"") {
		t.Fatalf("stub missing Instance literal:\n%s", out)
	}
	if !strings.Contains(out, "Address: [4]byte{0x10, 0x20, 0x30, 0x40}") {
		t.Fatalf("stub missing address bytes:\n%s", out)
	}
	// The stub must carry a freshly generated, non-zero key rather than a
	// placeholder.
	if strings.Contains(out, "TODO: 16-byte") {
		t.Fatalf("stub still has a key placeholder:\n%s", out)
	}
	if !strings.Contains(out, "Key:     [16]byte{") {
		t.Fatalf("stub missing key literal:\n%s", out)
	}
	if strings.Contains(out, "Key:     [16]byte{0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00}") {
		t.Fatalf("generated key is all zero:\n%s", out)
	}
}

func TestRandomAddressSkipsReservedAndDuplicate(t *testing.T) {
	inv := inventory.Inventory{{Address: [config.AddrLen]byte{1, 2, 3, 4}}}
	random := bytes.NewReader([]byte{
		0, 0, 0, 0, // reserved
		1, 2, 3, 4, // duplicate
		5, 6, 7, 8, // accepted
	})
	got, err := randomAddress(inv, random)
	if err != nil {
		t.Fatal(err)
	}
	if got != ([config.AddrLen]byte{5, 6, 7, 8}) {
		t.Fatalf("address = %X, want 05060708", got)
	}
}

// stubDongle is a radio.Dongle that does nothing, for exercising the dongle
// assignment path without hardware.
type stubDongle struct{}

func (stubDongle) Send([4]byte, []byte) error { return nil }
func (stubDongle) Receive([]byte) (int, bool) { return 0, false }
func (stubDongle) ReplyGuard() time.Duration  { return time.Millisecond }
func (stubDongle) Close() error               { return nil }

type errorReceivingStub struct {
	stubDongle
	err error
}

func (d errorReceivingStub) ReceiveWithError([]byte) (int, bool, error) {
	return 0, false, d.err
}

func TestClaimedDonglePreservesReceiveError(t *testing.T) {
	want := errors.New("USB stopped responding")
	d := &claimedDongle{Dongle: errorReceivingStub{err: want}}
	if _, _, err := d.ReceiveWithError(nil); !errors.Is(err, want) {
		t.Fatalf("ReceiveWithError = %v, want %v", err, want)
	}
}

type notifyingStub struct {
	stubDongle
	ready chan struct{}
}

func (d notifyingStub) ReceiveReady() <-chan struct{} { return d.ready }

func TestAssignedDongleForwardsReceiveNotification(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	ready := make(chan struct{}, 1)
	ready <- struct{}{}
	assigner := newDongleAssigner([]dongleType{{
		scheme:   "fake",
		discover: func() ([]string, error) { return []string{"A"}, nil },
		open: func(string, uint8, config.SpreadFactor, [node.AddrLen]byte) (radio.Dongle, error) {
			return notifyingStub{ready: ready}, nil
		},
	}})
	r := radio.NewReconnecting(ctx, func() (radio.Dongle, error) {
		return assigner.claim(37, config.SpreadFactorS8, [4]byte{1})
	}, time.Millisecond, time.Millisecond, slog.Default())
	defer r.Close()
	select {
	case <-r.ReceiveReady():
	case <-time.After(time.Second):
		t.Fatal("assignment wrapper lost the packet notification")
	}
}

// withFakeDongleType swaps dongleTypes for a single fake type whose discover
// returns the given selectors, restoring the original afterwards.
func withFakeDongleType(t *testing.T, selectors []string) {
	t.Helper()
	saved := dongleTypes
	t.Cleanup(func() { dongleTypes = saved })
	dongleTypes = []dongleType{{
		scheme:   "fake",
		discover: func() ([]string, error) { return append([]string(nil), selectors...), nil },
		open: func(string, uint8, config.SpreadFactor, [node.AddrLen]byte) (radio.Dongle, error) {
			return stubDongle{}, nil
		},
		guard: func(config.SpreadFactor) time.Duration { return time.Millisecond },
	}}
}

func mustAddr(t *testing.T, s string) [node.AddrLen]byte {
	t.Helper()
	a, err := node.ParseAddress(s)
	if err != nil {
		t.Fatalf("ParseAddress(%q): %v", s, err)
	}
	return a
}

// TestStartDonglesAlwaysStarts verifies the hub comes up even with no dongle
// connected: startDongles registers one radio per channel and never errors on an
// empty pool.
func TestStartDonglesAlwaysStarts(t *testing.T) {
	withFakeDongleType(t, nil) // no dongles connected

	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	eng := engine.New(engine.Options{
		HubAddr: mustAddr(t, "FFFFFF01"), Timeout: time.Second, Retries: 1,
	})

	chNames := map[uint8]string{37: "far", 38: "near"}
	sfByChannel := map[uint8]config.SpreadFactor{37: config.SpreadFactorS8, 38: config.SpreadFactorS2}

	diag, err := startDongles(ctx, eng, mustAddr(t, "FFFFFF01"), sfByChannel, chNames, slog.Default())
	if err != nil {
		t.Fatalf("startDongles with no dongles: %v", err)
	}
	if len(diag) != 2 {
		t.Fatalf("got %d diag entries, want 2 (one per channel)", len(diag))
	}
	// In ascending channel order, each labelled by its channel name.
	if diag[0].Name != "far" || diag[1].Name != "near" {
		t.Fatalf("diag names = %q, %q; want far, near", diag[0].Name, diag[1].Name)
	}
}

// TestDongleAssignerClaims verifies the assigner lends each connected dongle to
// at most one channel and releases it for reassignment on close.
func TestDongleAssignerClaims(t *testing.T) {
	withFakeDongleType(t, []string{"B", "A"}) // two interchangeable dongles
	a := newDongleAssigner(dongleTypes)
	hub := mustAddr(t, "FFFFFF01")

	// First claim takes the lowest-sorted free selector.
	d1, err := a.claim(37, config.SpreadFactorS8, hub)
	if err != nil {
		t.Fatalf("first claim: %v", err)
	}
	// Second claim takes the other one; the first is still held.
	d2, err := a.claim(38, config.SpreadFactorS2, hub)
	if err != nil {
		t.Fatalf("second claim: %v", err)
	}
	// No dongle left: a third channel gets errNoFreeDongle, not a double-assign.
	if _, err := a.claim(39, config.SpreadFactorS8, hub); err != errNoFreeDongle {
		t.Fatalf("third claim: got %v, want errNoFreeDongle", err)
	}
	// Closing one releases it back to the pool for reassignment.
	d1.Close()
	d3, err := a.claim(39, config.SpreadFactorS8, hub)
	if err != nil {
		t.Fatalf("claim after release: %v", err)
	}
	d2.Close()
	d3.Close()
}

func TestDongleAssignerSkipsFailedSelector(t *testing.T) {
	saved := dongleTypes
	t.Cleanup(func() { dongleTypes = saved })
	var opened []string
	dongleTypes = []dongleType{{
		scheme:   "fake",
		discover: func() ([]string, error) { return []string{"B", "A"}, nil },
		open: func(selector string, _ uint8, _ config.SpreadFactor, _ [node.AddrLen]byte) (radio.Dongle, error) {
			opened = append(opened, selector)
			if selector == "A" {
				return nil, errors.New("device unavailable")
			}
			return stubDongle{}, nil
		},
		guard: func(config.SpreadFactor) time.Duration { return time.Millisecond },
	}}

	assigner := newDongleAssigner(dongleTypes)
	dongle, err := assigner.claim(37, config.SpreadFactorS8, mustAddr(t, "FFFFFF01"))
	if err != nil {
		t.Fatalf("claim: %v", err)
	}
	dongle.Close()
	if len(opened) != 2 || opened[0] != "A" || opened[1] != "B" {
		t.Fatalf("opened selectors = %v, want [A B]", opened)
	}
}

// TestDongleAssignerEmpty verifies an empty pool yields errNoFreeDongle (the
// signal the supervisor retries on), not a hard failure.
func TestDongleAssignerPreservesOpenFailures(t *testing.T) {
	want := errors.New("incompatible firmware")
	assigner := newDongleAssigner([]dongleType{{
		scheme:   "py32",
		discover: func() ([]string, error) { return []string{"A"}, nil },
		open: func(string, uint8, config.SpreadFactor, [node.AddrLen]byte) (radio.Dongle, error) {
			return nil, want
		},
	}})
	_, err := assigner.claim(37, config.SpreadFactorS8, [4]byte{1})
	if !errors.Is(err, want) || !errors.Is(err, errNoFreeDongle) {
		t.Fatalf("open failures = %v", err)
	}
}

func TestDongleAssignerEmpty(t *testing.T) {
	withFakeDongleType(t, nil)
	a := newDongleAssigner(dongleTypes)
	if _, err := a.claim(37, config.SpreadFactorS8, mustAddr(t, "FFFFFF01")); err != errNoFreeDongle {
		t.Fatalf("claim on empty pool: got %v, want errNoFreeDongle", err)
	}
}

func TestSortedChannels(t *testing.T) {
	chs := sortedChannels(map[uint8]string{38: "near", 5: "lo", 37: "far"})
	want := []uint8{5, 37, 38}
	if len(chs) != len(want) {
		t.Fatalf("got %v, want %v", chs, want)
	}
	for i := range want {
		if chs[i] != want[i] {
			t.Fatalf("got %v, want %v", chs, want)
		}
	}
}
