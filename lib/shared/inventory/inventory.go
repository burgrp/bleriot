// Package inventory is the type-safe, code-as-configuration model of a BleRiot
// deployment. A site repository declares an Inventory (a slice of Instances) in
// Go and passes it to the host runtime; there is no JSON or external config.
//
// An Instance binds one physical device to:
//   - its identity: the RF address, XTEA key, and RF channel;
//   - its device type (a shared DeviceType describing the register table);
//   - optional per-device firmware settings, including its online timeout;
//   - optional deployment-specific Registry names for selected registers;
//   - its device-type-specific Config (any value, baked into the firmware image).
//
// Register identity on the wire is a stable, hand-assigned Tag (like a protobuf
// field number), not the slice position, so the register table can be reordered
// or extended over time without breaking deployed firmware. Tags are unique and
// non-zero within a device type and must never be reused once retired.
package inventory

import (
	"fmt"
	"time"

	"github.com/burgrp/bleriot/lib/shared/config"
	"github.com/burgrp/bleriot/lib/shared/firmware"
)

// RegType is the hub-side interpretation of a register's int32 wire value.
type RegType string

const (
	TypeInt   RegType = "int"
	TypeFloat RegType = "float"
	TypeBool  RegType = "bool"
)

// Conversion translates between the raw int32 carried by the BleRiot wire
// protocol and the typed value exposed through the Registry. Decode runs for
// values received from a node; Encode runs for consumer writes sent to a node.
//
// The zero value selects the natural conversion for Register.Type. A custom
// conversion on a writable register must define both functions. A read-only
// register may define Decode alone and must leave Encode nil.
type Conversion struct {
	Decode func(raw int32) (any, error)
	Encode func(value any) (int32, error)
}

// RegistryNames maps permanent register tags to deployment-specific Registry
// names. Each value is a complete Registry name; omitted tags retain the
// default "<instance>.<register>" name.
type RegistryNames map[uint16]string

// Register describes one register of a device type.
type Register struct {
	// Tag is the permanent wire identity of this register: unique and non-zero
	// within its DeviceType, never reused once retired. It is hand-assigned, like
	// a protobuf field number. The wire carries it as a uint16 (protocol REG
	// field), so tags may span the full 1..65535 range.
	Tag uint16
	// Name is the driver-facing register name (e.g. "setpoint"). It supplies the
	// default Registry name and remains unchanged by per-instance remapping.
	Name string
	// Type interprets the int32 wire value (int/float/bool).
	Type RegType
	// ReadOnly prevents Registry consumer writes from being sent to the node.
	// Read-only registers may use a one-way Conversion with Decode only.
	ReadOnly bool
	// Conversion optionally translates between raw wire values and values exposed
	// through the Registry. Its zero value selects the default for Type.
	Conversion Conversion
	// Metadata is arbitrary descriptive data forwarded to the Registry.
	Metadata map[string]string
}

// DeviceType describes a class of device (e.g. "bob"). It is a shared,
// per-type artifact authored once in the device-type module and referenced by
// every Instance of that type.
type DeviceType struct {
	// Name is a stable, human-readable type name.
	Name string
	// Registers is the device's register table. Slice order is irrelevant to the
	// wire; each register is identified by its Tag.
	Registers []Register
	// Chip is the MCU the device's firmware runs on. It tells the build tooling
	// how to build the image (TinyGo target) and flash it (pyocd target and CMSIS
	// pack). The running hub ignores it.
	Chip Chip
	// Firmware identifies the importable node runtime and its board-owned build
	// and flash policy.
	Firmware firmware.Manifest
}

// Chip describes how to build and flash firmware for an MCU type. It is a
// firmware/hardware fact of a device type, not a per-device deployment fact, so
// it lives on the DeviceType. Predefined Puya PY32 chips are provided by the
// puya package (e.g. puya.PY32F030x8); a site can also declare its own.
type Chip struct {
	// Name identifies the chip in errors, e.g. "py32f030x8".
	Name string
	// TinygoTarget is the tinygo --target name used to build the firmware image,
	// e.g. "py32f030x8".
	TinygoTarget string
	// PyocdTarget is the pyocd target name used to flash the image, e.g.
	// "py32f030x8".
	PyocdTarget string
	// CmsisPack is the pyocd CMSIS pack that provides the target definition, e.g.
	// "PY32F030".
	CmsisPack string
}

// Channel is an RF channel together with the spreading factor every node on it
// uses. Spreading factor is a property of the channel as driven by a dongle (a
// dongle transmits one factor at a time), not of an individual node. Declare
// each channel once and share that value across instances; validation rejects
// inconsistent assignments.
type Channel struct {
	// Name is the channel's human-readable identity, e.g. "far". It is required
	// and must be unique: the hub uses it to scope per-channel diagnostic registers
	// (e.g. "diag.channel.far.state"), so two channels may not share a name and
	// one channel number may not carry two names.
	Name string
	// Number is the raw RF channel number: 0..83 selects 2400..2483 MHz.
	Number uint8
	// SpreadFactor is the BLE Coded PHY spreading factor used on this channel. The
	// zero value is config.SpreadFactorS8 (highest range), so a bare
	// Channel{Name: n, Number: m} keeps the historical spreading factor.
	SpreadFactor config.SpreadFactor
}

// Instance is one physical device in the deployment.
type Instance struct {
	// Name uniquely identifies this device within the inventory; it scopes the
	// device's register names in the Registry (e.g. "kitchen").
	Name string
	// Disabled excludes this instance from the hub, not validation or node
	// tooling. The zero value keeps the device enabled.
	Disabled bool
	// Address is the node's random, nonzero RF address. It is generated by the
	// "node new" command and baked into the firmware image by "node build".
	Address [config.AddrLen]byte
	// Key is the device's XTEA shared key.
	Key [config.KeyLen]byte
	// Channel is the device's RF channel and the spreading factor it shares with
	// every other node on that channel.
	Channel Channel
	// Type is the device's type (register table).
	Type DeviceType

	// OnlineTimeout is how long firmware continues to report online after
	// receiving a valid packet. Zero uses node.DefaultOnlineTimeout (10 seconds).
	OnlineTimeout time.Duration
	// RegistryNames optionally replaces the complete Registry name for selected
	// register tags. It is deployment-specific and does not alter the device
	// type's register names or wire identities.
	RegistryNames RegistryNames
	// Config is the device-type-specific configuration baked into the node's
	// firmware image by "node build". It may be any value the firmware's Run
	// function accepts; nil means no config.
	Config any
}

// RegistryName returns the complete Registry name for register. An explicit
// per-instance mapping wins; otherwise the device and register names are joined
// using the historical "<instance>.<register>" convention.
func (inst Instance) RegistryName(register Register) string {
	if name, ok := inst.RegistryNames[register.Tag]; ok {
		return name
	}
	return inst.Name + "." + register.Name
}

// Inventory is the full set of devices in a deployment.
type Inventory []Instance

// Enabled returns a new slice of instances that participate in the hub,
// preserving inventory order. Node tooling uses the full inventory instead.
func (inv Inventory) Enabled() Inventory {
	enabled := make(Inventory, 0, len(inv))
	for _, inst := range inv {
		if !inst.Disabled {
			enabled = append(enabled, inst)
		}
	}
	return enabled
}

// Validate checks the device type's register table: Tags must be non-zero and
// unique, register names must be non-empty and unique, and custom value
// conversions must agree with the register's access mode.
func (dt DeviceType) Validate() error {
	if dt.Name == "" {
		return fmt.Errorf("device type: name is required")
	}
	if !dt.Firmware.IsZero() {
		if err := dt.Firmware.Validate(); err != nil {
			return fmt.Errorf("device type %q: %w", dt.Name, err)
		}
	}
	seenTag := make(map[uint16]bool, len(dt.Registers))
	seenName := make(map[string]bool, len(dt.Registers))
	for _, r := range dt.Registers {
		if r.Tag == 0 {
			return fmt.Errorf("device type %q: register %q has reserved tag 0", dt.Name, r.Name)
		}
		if seenTag[r.Tag] {
			return fmt.Errorf("device type %q: duplicate register tag %d", dt.Name, r.Tag)
		}
		seenTag[r.Tag] = true
		if r.Name == "" {
			return fmt.Errorf("device type %q: register with tag %d has no name", dt.Name, r.Tag)
		}
		if seenName[r.Name] {
			return fmt.Errorf("device type %q: duplicate register name %q", dt.Name, r.Name)
		}
		seenName[r.Name] = true
		if r.ReadOnly {
			if r.Conversion.Encode != nil {
				return fmt.Errorf("device type %q: read-only register %q must not define Conversion.Encode", dt.Name, r.Name)
			}
		} else if (r.Conversion.Decode == nil) != (r.Conversion.Encode == nil) {
			return fmt.Errorf("device type %q: writable register %q must define both Conversion.Decode and Conversion.Encode", dt.Name, r.Name)
		}
	}
	return nil
}

// Validate checks the whole inventory: every device type's register table is
// valid; instance names, nonzero addresses, and resolved Registry names are
// unique; Registry name mappings refer to existing tags and non-empty names;
// channel numbers are in 0..83; spread factors are S8 or S2 and uniform per
// channel; and channel names and numbers form a one-to-one mapping.
func (inv Inventory) Validate() error {
	seenName := make(map[string]bool, len(inv))
	seenAddress := make(map[[config.AddrLen]byte]string, len(inv))
	type registryOwner struct {
		instance string
		register string
	}
	seenRegistryName := make(map[string]registryOwner)
	for i, inst := range inv {
		if inst.Name == "" {
			return fmt.Errorf("instance %d: name is required", i)
		}
		if seenName[inst.Name] {
			return fmt.Errorf("duplicate instance name %q", inst.Name)
		}
		seenName[inst.Name] = true
		if inst.OnlineTimeout < 0 {
			return fmt.Errorf("instance %q: online timeout must not be negative", inst.Name)
		}
		if inst.Address == ([config.AddrLen]byte{}) {
			return fmt.Errorf("instance %q: address 0 is reserved", inst.Name)
		}
		if owner, ok := seenAddress[inst.Address]; ok {
			return fmt.Errorf("instances %q and %q have duplicate address %X", owner, inst.Name, inst.Address)
		}
		seenAddress[inst.Address] = inst.Name
		if err := inst.Type.Validate(); err != nil {
			return fmt.Errorf("instance %q: %w", inst.Name, err)
		}
		registerByTag := make(map[uint16]string, len(inst.Type.Registers))
		for _, register := range inst.Type.Registers {
			registerByTag[register.Tag] = register.Name
		}
		for tag, name := range inst.RegistryNames {
			if _, ok := registerByTag[tag]; !ok {
				return fmt.Errorf("instance %q: RegistryNames contains unknown register tag %d", inst.Name, tag)
			}
			if name == "" {
				return fmt.Errorf("instance %q: RegistryNames tag %d has an empty Registry name", inst.Name, tag)
			}
		}
		for _, register := range inst.Type.Registers {
			name := inst.RegistryName(register)
			if owner, ok := seenRegistryName[name]; ok {
				return fmt.Errorf("Registry name %q is used by instance %q register %q and instance %q register %q",
					name, owner.instance, owner.register, inst.Name, register.Name)
			}
			seenRegistryName[name] = registryOwner{instance: inst.Name, register: register.Name}
		}
	}
	if err := inv.validateChannels(); err != nil {
		return err
	}
	if _, err := inv.SpreadFactorByChannel(); err != nil {
		return err
	}
	return nil
}

// validateChannels checks that every channel has a non-empty name and that names
// and numbers form a one-to-one mapping: a channel number must not carry two
// names, and a name must not be reused for two numbers. The hub scopes
// per-channel diagnostic registers by channel name, so a collision would mix
// two endpoints' metrics under one register.
func (inv Inventory) validateChannels() error {
	nameByNum := make(map[uint8]string, len(inv))
	numByName := make(map[string]uint8, len(inv))
	for _, inst := range inv {
		ch := inst.Channel
		if ch.Number > config.MaxRFChannel {
			return fmt.Errorf("instance %q: RF channel %d is outside 0..83", inst.Name, ch.Number)
		}
		if ch.SpreadFactor != config.SpreadFactorS8 && ch.SpreadFactor != config.SpreadFactorS2 {
			return fmt.Errorf("instance %q: channel %d has invalid spreading factor %d", inst.Name, ch.Number, ch.SpreadFactor)
		}
		if ch.Name == "" {
			return fmt.Errorf("instance %q: channel %d has no name", inst.Name, ch.Number)
		}
		if prev, ok := nameByNum[ch.Number]; ok && prev != ch.Name {
			return fmt.Errorf("channel %d has two names %q and %q", ch.Number, prev, ch.Name)
		}
		if prev, ok := numByName[ch.Name]; ok && prev != ch.Number {
			return fmt.Errorf("channel name %q used for two numbers %d and %d", ch.Name, prev, ch.Number)
		}
		nameByNum[ch.Number] = ch.Name
		numByName[ch.Name] = ch.Number
	}
	return nil
}

// ChannelNames maps each RF channel number in the inventory to its name. The hub
// uses it to label per-channel diagnostic registers by channel name. Call
// Validate first to ensure the mapping is one-to-one.
func (inv Inventory) ChannelNames() map[uint8]string {
	names := make(map[uint8]string, len(inv))
	for _, inst := range inv {
		names[inst.Channel.Number] = inst.Channel.Name
	}
	return names
}

// SpreadFactorByChannel maps each RF channel number in the inventory to the
// spreading factor its nodes use. It returns an error if two nodes on the same
// channel number disagree: the hub drives one spreading factor per
// channel/dongle, so a channel must be uniform. The hub uses the result to
// configure each dongle.
func (inv Inventory) SpreadFactorByChannel() (map[uint8]config.SpreadFactor, error) {
	byChannel := make(map[uint8]config.SpreadFactor, len(inv))
	owner := make(map[uint8]string, len(inv))
	for _, inst := range inv {
		ch := inst.Channel
		if prev, ok := byChannel[ch.Number]; ok && prev != ch.SpreadFactor {
			return nil, fmt.Errorf("channel %d: instance %q uses spreading factor %d but %q uses %d; "+
				"a channel must use one spreading factor", ch.Number, inst.Name, ch.SpreadFactor, owner[ch.Number], prev)
		}
		byChannel[ch.Number] = ch.SpreadFactor
		owner[ch.Number] = inst.Name
	}
	return byChannel, nil
}
