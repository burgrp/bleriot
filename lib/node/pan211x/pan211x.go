//go:build tinygo

package pan211x

import (
	"machine"

	"github.com/burgrp/bleriot/lib/node"
	"github.com/burgrp/bleriot/lib/shared/config"
	"github.com/burgrp/tinygo-drivers/bb/spi"
	"github.com/burgrp/tinygo-drivers/pan211x"
)

// StartNode starts a BleRiot node with a PAN211x radio on the given SPI pins.
// It returns errors in provisioning. Hardware initialization failures leave
// the node offline and are retried by subsequent polls.
func StartNode(prov node.Provisioning, pinSpiSck, pinSpiData, pinSpiCsn machine.Pin, device node.Device) (*node.Node, error) {
	return StartNodeWithRecoveryHook(prov, pinSpiSck, pinSpiData, pinSpiCsn, device, nil)
}

// StartNodeWithRecoveryHook is like StartNode. It also calls beforeRecovery
// before reinitializing a previously configured radio.
func StartNodeWithRecoveryHook(prov node.Provisioning, pinSpiSck, pinSpiData, pinSpiCsn machine.Pin, device node.Device, beforeRecovery func()) (*node.Node, error) {
	if prov.Channel > config.MaxRFChannel {
		return nil, pan211x.ErrInvalidChannel
	}
	r := &radio{
		driver:       pan211x.NewDriverBLELongRange(pan211x.NewRegistersSPI(spi.NewMaster(pinSpiSck, pinSpiData), pinSpiCsn)),
		address:      prov.Address,
		channel:      prov.Channel,
		spreadFactor: pan211x.SpreadFactor(prov.SpreadFactor),
	}
	n, err := node.New(r, prov, device)
	if err != nil {
		return nil, err
	}
	r.onInterrupt = func() {
		n.MarkOffline()
		if beforeRecovery != nil {
			beforeRecovery()
		}
	}

	r.initialize()
	return n, nil
}
