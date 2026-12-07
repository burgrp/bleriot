package pan211x

import (
	"time"
	_ "unsafe" // for go:linkname of runtime.nanotime

	"github.com/burgrp/bleriot/lib/shared/protocol"
	"github.com/burgrp/tinygo-drivers/pan211x"
)

const (
	replyTimeout = 30 * time.Second
	initRetry    = 5 * time.Second
)

const (
	radioReady = 1 << iota
	replySent
	initErrorReported
)

//go:linkname nanotime runtime.nanotime
func nanotime() int64

type radio struct {
	nextAttempt  time.Duration
	driver       *pan211x.DriverBLELongRange
	onInterrupt  func()
	address      [4]byte
	channel      uint8
	spreadFactor pan211x.SpreadFactor
	status       uint8
}

func (r *radio) Receive(buf []byte) (int, bool) {
	return r.receiveAt(time.Duration(nanotime()), buf)
}

func (r *radio) receiveAt(now time.Duration, buf []byte) (int, bool) {
	if now >= r.nextAttempt {
		if r.status&radioReady != 0 {
			hadContact := r.status&replySent != 0
			r.status = 0
			r.onInterrupt()
			if hadContact {
				println("PAN211x: reply timeout; restarting")
			}
			// Give the application one offline poll before initialization.
		} else {
			r.initialize()
		}
		return 0, false
	}
	if r.status&radioReady == 0 {
		return 0, false
	}
	return r.driver.Receive(buf)
}

func (r *radio) Send(dst [4]byte, packet []byte) error {
	if err := r.driver.Send(dst, packet); err != nil {
		return err
	}
	r.nextAttempt = time.Duration(nanotime()) + replyTimeout
	r.status |= replySent
	return nil
}

func (r *radio) initialize() {
	err := r.configure()
	now := time.Duration(nanotime())
	if err != nil {
		r.nextAttempt = now + initRetry
		if r.status&initErrorReported == 0 {
			println("PAN211x: init failed:", err.Error())
		}
		r.status = initErrorReported
		return
	}
	r.status = radioReady
	r.nextAttempt = now + replyTimeout
}

func (r *radio) configure() error {
	// Reuse the driver and bus on every attempt, including with a leaking GC.
	if err := r.driver.Init(pan211x.ConfigBLELongRange{
		PayloadLen:      protocol.PacketLen,
		SerialInterface: pan211x.SerialInterfaceSPI3W,
		SpreadFactor:    r.spreadFactor,
	}); err != nil {
		return err
	}
	if err := r.driver.SetChannelRF(r.channel, r.channel); err != nil {
		return err
	}
	return r.driver.EnableRxAddress(0, r.address)
}
