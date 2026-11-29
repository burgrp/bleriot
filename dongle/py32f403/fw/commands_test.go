package main

import (
	"errors"
	"testing"

	"github.com/burgrp/bleriot/lib/shared/config"
	"github.com/burgrp/bleriot/lib/shared/dongle"
	"github.com/burgrp/bleriot/lib/shared/protocol"
)

type fakeRadio struct {
	channel           uint8
	sf                config.SpreadFactor
	address           [4]byte
	payload           [protocol.PacketLen]byte
	configures, sends int
	err               error
}

func (r *fakeRadio) Configure(channel uint8, sf config.SpreadFactor, address [4]byte) error {
	r.configures++
	r.channel, r.sf, r.address = channel, sf, address
	return r.err
}

func (r *fakeRadio) Send(address [4]byte, payload []byte) error {
	r.sends++
	r.address = address
	copy(r.payload[:], payload)
	return r.err
}

func command(t *testing.T, c *controller, kind byte, payload []byte) dongle.Frame {
	t.Helper()
	req := dongle.Frame{Kind: kind, Sequence: 17, Len: uint8(len(payload))}
	copy(req.Payload[:], payload)
	var buf [dongle.MaxFrame]byte
	n, err := req.Encode(buf[:])
	if err != nil {
		t.Fatal(err)
	}
	return c.handle(buf[:n])
}

func TestConfigureAndTransmit(t *testing.T) {
	radio := &fakeRadio{}
	c := controller{radio: radio}
	cfg := []byte{37, byte(config.SpreadFactorS2), 1, 2, 3, 4}
	response := command(t, &c, dongle.Configure, cfg)
	if response.Status != dongle.StatusOK || response.Sequence != 17 || !c.configured ||
		radio.channel != 37 || radio.sf != config.SpreadFactorS2 || radio.address != ([4]byte{1, 2, 3, 4}) {
		t.Fatalf("configure = %+v, radio %+v", response, radio)
	}
	var tx [4 + protocol.PacketLen]byte
	tx[0] = 5
	for i := range tx[4:] {
		tx[4+i] = byte(i)
	}
	response = command(t, &c, dongle.Transmit, tx[:])
	if response.Kind != dongle.Transmit|dongle.Response || response.Status != dongle.StatusOK ||
		radio.sends != 1 || radio.address != ([4]byte{5}) {
		t.Fatalf("transmit = %+v, radio %+v", response, radio)
	}
	for i, b := range radio.payload {
		if b != byte(i) {
			t.Fatalf("TX payload = %x", radio.payload)
		}
	}
	if response := command(t, &c, dongle.Hello, nil); response.Status != dongle.StatusOK || c.configured {
		t.Fatalf("new session did not reset radio configuration: %+v", response)
	}
}

func TestInvalidCommandsNeverTouchRadio(t *testing.T) {
	for _, tc := range []struct {
		name   string
		kind   byte
		data   []byte
		status dongle.Status
	}{
		{"unconfigured TX", dongle.Transmit, make([]byte, 17), dongle.StatusNotConfigured},
		{"short TX", dongle.Transmit, make([]byte, 16), dongle.StatusInvalid},
		{"short config", dongle.Configure, []byte{37}, dongle.StatusInvalid},
		{"channel", dongle.Configure, []byte{84, 0, 1, 2, 3, 4}, dongle.StatusInvalid},
		{"spread factor", dongle.Configure, []byte{37, 2, 1, 2, 3, 4}, dongle.StatusInvalid},
		{"zero address", dongle.Configure, []byte{37, 0, 0, 0, 0, 0}, dongle.StatusInvalid},
		{"unknown command", 10, nil, dongle.StatusInvalid},
	} {
		t.Run(tc.name, func(t *testing.T) {
			radio := &fakeRadio{}
			c := controller{radio: radio}
			if got := command(t, &c, tc.kind, tc.data); got.Status != tc.status {
				t.Fatalf("status = %v, want %v", got.Status, tc.status)
			}
			if radio.configures != 0 || radio.sends != 0 {
				t.Fatal("invalid command touched radio hardware")
			}
		})
	}
}

func TestRadioFailureDisablesTraffic(t *testing.T) {
	radio := &fakeRadio{err: errors.New("calibration failed")}
	c := controller{radio: radio}
	cfg := []byte{37, 0, 1, 2, 3, 4}
	if got := command(t, &c, dongle.Configure, cfg); got.Status != dongle.StatusRadio || c.configured {
		t.Fatalf("failed configure = %+v", got)
	}
	radio.err = nil
	command(t, &c, dongle.Configure, cfg)
	radio.err = errors.New("TX-to-RX switch failed")
	if got := command(t, &c, dongle.Transmit, make([]byte, 17)); got.Status != dongle.StatusRadio || c.configured {
		t.Fatalf("failed TX = %+v", got)
	}
	if got := command(t, &c, dongle.Transmit, make([]byte, 17)); got.Status != dongle.StatusNotConfigured || radio.sends != 1 {
		t.Fatalf("traffic continued after radio failure: %+v", got)
	}
}

func TestMalformedFrameReturnsFault(t *testing.T) {
	c := controller{radio: &fakeRadio{}}
	if got := c.handle([]byte{'B'}); got.Kind != dongle.Fault || got.Status != dongle.StatusInvalid {
		t.Fatalf("malformed frame = %+v", got)
	}
	if got := c.handle([]byte{'B', 'R', dongle.Version + 1, dongle.Hello, 1, 0, 0, 0}); got.Status != dongle.StatusVersion {
		t.Fatalf("unsupported version = %+v", got)
	}
}
