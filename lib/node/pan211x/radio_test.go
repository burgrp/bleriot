package pan211x

import (
	"errors"
	"testing"
	"time"

	driver "github.com/burgrp/tinygo-drivers/pan211x"
)

var errBus = errors.New("radio bus unavailable")

type radioRegisters struct {
	readCount  int
	writeCount int
	writeErr   error
	written    [256]uint8
}

func (r *radioRegisters) Read(reg uint8) (uint8, error) {
	r.readCount++
	switch reg {
	case driver.P1_OTP_DATA:
		return driver.OTP_VALID_VAL, nil
	case driver.P1_CAL_STATUS_VCO:
		return driver.CAL_VCO_DONE_BIT, nil
	case driver.P1_CAL_STATUS_DONE:
		return driver.CAL_DONE_BIT, nil
	case driver.P1_CAL_STATUS_PHASE1:
		return driver.CAL_PHASE1_DONE_BIT, nil
	case driver.RFIRQFLG:
		return driver.IRQ_TX, nil
	default:
		return r.written[reg], nil
	}
}

func (r *radioRegisters) Write(reg, value uint8) error {
	r.writeCount++
	if r.writeErr != nil {
		return r.writeErr
	}
	r.written[reg] = value
	return nil
}

func (*radioRegisters) WriteBuffer(uint8, []byte) error { return nil }
func (*radioRegisters) ReadBuffer(uint8, []byte) error  { return nil }

func TestRecoveryNotifiesDeviceBeforeReinitializingAndPacesRetries(t *testing.T) {
	regs := &radioRegisters{writeErr: errBus}
	interruptions := 0
	r := &radio{
		driver:      driver.NewDriverBLELongRange(regs),
		status:      radioReady,
		nextAttempt: replyTimeout,
		onInterrupt: func() { interruptions++ },
	}

	r.receiveAt(replyTimeout-time.Nanosecond, nil)
	if r.status&radioReady == 0 || regs.readCount != 1 || interruptions != 0 {
		t.Fatal("radio did not poll normally before the deadline")
	}
	if _, ok := r.receiveAt(replyTimeout, nil); ok || r.status&radioReady != 0 || regs.writeCount != 0 || interruptions != 1 {
		t.Fatal("deadline did not report an offline poll before starting initialization")
	}
	before := time.Duration(nanotime())
	r.receiveAt(replyTimeout, nil)
	after := time.Duration(nanotime())
	if r.status&radioReady != 0 || regs.writeCount != 1 || r.nextAttempt < before+initRetry || r.nextAttempt > after+initRetry {
		t.Fatalf("failed initialization did not schedule a retry after %v", initRetry)
	}
	r.receiveAt(r.nextAttempt-time.Nanosecond, nil)
	if regs.readCount != 1 || regs.writeCount != 1 || interruptions != 1 {
		t.Fatal("retry polled or notified again during backoff")
	}
	regs.writeErr = nil
	r.channel = 49
	r.address = [4]byte{1, 2, 3, 4}
	r.receiveAt(r.nextAttempt, nil)
	if r.status&radioReady == 0 || interruptions != 1 {
		t.Fatal("retry did not restore the radio at the deadline")
	}
	if regs.written[driver.RF_CHANNEL_CFG] != r.channel ||
		regs.written[driver.WHITEN_CFG] != driver.ACCADDR_SCR_DIS_BIT|r.channel ||
		regs.written[driver.STATE_CFG] != driver.STATE_RX || regs.written[driver.RXPIPE_CFG]&1 == 0 {
		t.Fatal("retry did not restore the channel and RX mode")
	}
	for i, value := range r.address {
		if regs.written[driver.PIPE0_RXADDR0+uint8(i)] != value {
			t.Fatal("retry did not restore the receive address")
		}
	}
}

func TestOnlySuccessfulReplyExtendsRecoveryDeadline(t *testing.T) {
	regs := &radioRegisters{}
	r := &radio{driver: driver.NewDriverBLELongRange(regs), status: radioReady}
	before := time.Duration(nanotime())
	if err := r.Send([4]byte{}, nil); err != nil {
		t.Fatal(err)
	}
	after := time.Duration(nanotime())
	if r.nextAttempt < before+replyTimeout || r.nextAttempt > after+replyTimeout {
		t.Fatal("successful reply did not extend the recovery deadline")
	}
	deadline := r.nextAttempt
	regs.writeErr = errBus
	if err := r.Send([4]byte{}, nil); !errors.Is(err, errBus) || r.nextAttempt != deadline {
		t.Fatal("failed reply extended the recovery deadline or hid the error")
	}
}
