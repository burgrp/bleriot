//go:build tinygo && py32f403xx

package main

import (
	"machine"
	"machine/usb"
	"machine/usb/descriptor"
	"runtime/interrupt"
	"runtime/volatile"
	"time"
	"unsafe"

	"github.com/burgrp/bleriot/lib/shared/config"
	"github.com/burgrp/bleriot/lib/shared/dongle"
	"github.com/burgrp/bleriot/lib/shared/protocol"
	"github.com/burgrp/tinygo-drivers/bb/spi"
	"github.com/burgrp/tinygo-drivers/pan211x"
)

var (
	commandBuffer     [dongle.MaxFrame]byte
	commandSize       int
	commandPending    bool
	commandGeneration uint32
)

var usbDescriptors = descriptor.Descriptor{
	Device: []byte{
		18, 1, 0, 2, 0, 0, 0, 64,
		0, 0, 0, 0, 0, 1, 1, 2, 3, 1,
	},
	Configuration: []byte{
		9, 2, 32, 0, 1, 1, 0, 0x80, 50,
		9, 4, 0, 0, 2, 0xff, dongle.USBSubclass, dongle.Version, 0,
		7, 5, dongle.EndpointOut, 2, 64, 0, 0,
		7, 5, dongle.EndpointIn, 2, 64, 0, 0,
	},
}

func captureCommand(data []byte) bool {
	copy(commandBuffer[:], data)
	commandSize = len(data)
	commandGeneration = machine.USBConfigurationGeneration()
	commandPending = true
	return false
}

func takeCommand(buf []byte) (int, bool, uint32) {
	state := interrupt.Disable()
	n, pending := commandSize, commandPending
	generation := commandGeneration
	if pending {
		copy(buf, commandBuffer[:n])
		commandPending = false
	}
	interrupt.Restore(state)
	return n, pending, generation
}

func usbSerial() string {
	// PY32F403 Datasheet Rev1.3, Table4-1: UID starts at0x1fff5800.
	var text [24]byte
	const hex = "0123456789ABCDEF"
	for i := 0; i < 12; i++ {
		b := (*volatile.Register8)(unsafe.Pointer(uintptr(0x1fff5800 + i))).Get()
		text[2*i], text[2*i+1] = hex[b>>4], hex[b&15]
	}
	return string(text[:])
}

type checkedRegisters struct {
	pan211x.Registers
	err error
}

func (r *checkedRegisters) record(err error) {
	if r.err == nil {
		r.err = err
	}
}

func (r *checkedRegisters) takeError() error {
	err := r.err
	r.err = nil
	return err
}

func (r *checkedRegisters) Read(reg uint8) (uint8, error) {
	value, err := r.Registers.Read(reg)
	r.record(err)
	return value, err
}

func (r *checkedRegisters) Write(reg, value uint8) error {
	err := r.Registers.Write(reg, value)
	r.record(err)
	return err
}

func (r *checkedRegisters) ReadBuffer(reg uint8, buf []byte) error {
	err := r.Registers.ReadBuffer(reg, buf)
	r.record(err)
	return err
}

func (r *checkedRegisters) WriteBuffer(reg uint8, buf []byte) error {
	err := r.Registers.WriteBuffer(reg, buf)
	r.record(err)
	return err
}

type hardwareRadio struct {
	registers *checkedRegisters
	driver    *pan211x.DriverBLELongRange
}

func (r *hardwareRadio) Configure(channel uint8, sf config.SpreadFactor, address [4]byte) error {
	r.registers.takeError()
	if err := r.driver.Init(pan211x.ConfigBLELongRange{
		PayloadLen:      protocol.PacketLen,
		SpreadFactor:    pan211x.SpreadFactor(sf),
		SerialInterface: pan211x.SerialInterfaceSPI3W,
	}); err != nil {
		return err
	}
	if err := r.driver.SetChannelRF(channel, channel); err != nil {
		return err
	}
	return r.driver.EnableRxAddress(0, address)
}

func (r *hardwareRadio) Send(address [4]byte, payload []byte) error {
	machine.PB7.High()
	err := r.driver.Send(address, payload)
	transportErr := r.registers.takeError()
	if err == nil {
		err = transportErr
	}
	if err == nil {
		machine.PB7.Low()
	}
	return err
}

func main() {
	machine.PB6.Configure(machine.PinConfig{Mode: machine.PinOutput})
	machine.PB7.Configure(machine.PinConfig{Mode: machine.PinOutput})
	machine.PB6.Low()
	machine.PB7.Low()

	registers := &checkedRegisters{Registers: pan211x.NewRegistersSPI(spi.NewMaster(machine.PA5, machine.PA6), machine.PA4)}
	radio := &hardwareRadio{registers: registers, driver: pan211x.NewDriverBLELongRange(registers)}
	control := controller{radio: radio}

	usb.VendorID, usb.ProductID = dongle.VendorID, dongle.ProductID
	usb.Manufacturer, usb.Product, usb.Serial = "Drake Consulting s.r.o.", dongle.USBProduct, usbSerial()
	machine.ConfigureUSBEndpoint(usbDescriptors, []usb.EndpointConfig{
		{Index: 1, Type: usb.ENDPOINT_TYPE_BULK, DelayRxHandler: captureCommand},
		{Index: 2, IsIn: true, Type: usb.ENDPOINT_TYPE_BULK},
	}, nil)
	machine.USBDev.Configure(machine.UARTConfig{})

	var input, output [dongle.MaxFrame]byte
	var radioBuffer [128]byte
	var queue [16][protocol.PacketLen]byte
	var head, count int
	var reply dongle.Frame
	var replyPending bool
	var fault dongle.Status
	var greenUntil time.Time
	generation := machine.USBConfigurationGeneration()

	for {
		current := machine.USBConfigurationGeneration()
		if current != generation {
			generation = current
			control.configured = false
			head, count, replyPending, fault = 0, 0, false, dongle.StatusOK
			state := interrupt.Disable()
			if commandGeneration != current {
				commandPending = false
			}
			interrupt.Restore(state)
		}
		if !machine.USBDev.InitEndpointComplete {
			continue
		}
		if !replyPending {
			if n, pending, captured := takeCommand(input[:]); pending && captured == generation {
				reply = control.handle(input[:n])
				if machine.USBConfigurationGeneration() != generation {
					continue
				}
				if reply.Kind == dongle.Hello|dongle.Response || reply.Kind == dongle.Configure|dongle.Response {
					head, count, fault = 0, 0, dongle.StatusOK
				}
				if reply.Status != dongle.StatusOK {
					machine.PB7.High()
				} else {
					machine.PB7.Low()
				}
				replyPending = true
			}
		}

		if control.configured {
			n, received := radio.driver.Receive(radioBuffer[:])
			err := registers.takeError()
			if err != nil || received && n != protocol.PacketLen {
				fault = dongle.StatusRadio
			} else if received {
				if count == len(queue) {
					fault = dongle.StatusOverflow
				} else {
					copy(queue[(head+count)%len(queue)][:], radioBuffer[:n])
					count++
					machine.PB6.High()
					greenUntil = time.Now().Add(10 * time.Millisecond)
				}
			}
			if fault != dongle.StatusOK {
				control.configured = false
				count = 0
				machine.PB7.High()
			}
		}
		if !greenUntil.IsZero() && !time.Now().Before(greenUntil) {
			machine.PB6.Low()
			greenUntil = time.Time{}
		}

		frame := dongle.Frame{}
		switch {
		case replyPending:
			frame = reply
		case fault != dongle.StatusOK:
			frame.Kind, frame.Status = dongle.Fault, fault
		case count > 0:
			frame.Kind, frame.Len = dongle.Received, protocol.PacketLen
			copy(frame.Payload[:], queue[head][:])
		default:
			continue
		}
		n, err := frame.Encode(output[:])
		if err != nil {
			panic(err)
		}
		state := interrupt.Disable()
		if machine.USBConfigurationGeneration() != generation || !machine.SendUSBInPacket(2, output[:n]) {
			interrupt.Restore(state)
			continue
		}
		switch {
		case replyPending:
			replyPending = false
			machine.AckUsbOutTransfer(1)
		case fault != dongle.StatusOK:
			fault = dongle.StatusOK
		default:
			head = (head + 1) % len(queue)
			count--
		}
		interrupt.Restore(state)
	}
}
