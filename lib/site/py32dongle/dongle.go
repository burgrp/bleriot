// Package py32dongle implements a PAN211x radio over native USB bulk packets.
// The PY32 firmware owns the radio registers and TX-to-RX switching.
package py32dongle

import (
	"crypto/rand"
	"errors"
	"fmt"
	"io"
	"sync"
	"syscall"
	"time"

	"github.com/burgrp/bleriot/lib/shared/config"
	"github.com/burgrp/bleriot/lib/shared/dongle"
	"github.com/burgrp/bleriot/lib/shared/protocol"
)

var (
	ErrNotFound        = errors.New("py32dongle: device not found")
	ErrClosed          = errors.New("py32dongle: device closed")
	ErrCommandTimeout  = errors.New("py32dongle: command timeout")
	ErrReceiveOverflow = errors.New("py32dongle: receive queue overflow")
)

type FirmwareError struct {
	Status dongle.Status
}

func (e *FirmwareError) Error() string {
	return "py32dongle: firmware: " + e.Status.String()
}

type pendingCommand struct {
	kind     byte
	sequence uint16
	reply    chan dongle.Frame
}

type Dongle struct {
	transport io.ReadWriteCloser
	commandMu sync.Mutex
	mu        sync.Mutex
	sequence  uint16
	pending   *pendingCommand
	err       error

	packets        chan [protocol.PacketLen]byte
	ready          chan struct{}
	done           chan struct{}
	readDone       chan struct{}
	doneOnce       sync.Once
	closeOnce      sync.Once
	closeErr       error
	commandTimeout time.Duration
}

func Open(selector string, channel uint8, sf config.SpreadFactor, rxAddr [4]byte) (*Dongle, error) {
	if channel > 83 || sf > config.SpreadFactorS2 || rxAddr == ([4]byte{}) {
		return nil, errors.New("py32dongle: invalid radio configuration")
	}
	transport, err := openUSB(selector)
	if err != nil {
		return nil, err
	}
	var seed [2]byte
	if _, err := rand.Read(seed[:]); err != nil {
		return nil, errors.Join(fmt.Errorf("py32dongle: session sequence: %w", err), transport.Close())
	}
	d := newDongle(transport, uint16(seed[0])|uint16(seed[1])<<8)
	if err := d.initialize(channel, sf, rxAddr); err != nil {
		return nil, errors.Join(err, d.Close())
	}
	return d, nil
}

func (d *Dongle) initialize(channel uint8, sf config.SpreadFactor, rxAddr [4]byte) error {
	info, err := d.command(dongle.Hello, nil)
	if err != nil {
		return err
	}
	if info.Len != dongle.HelloLen || string(info.Payload[:4]) != dongle.HelloSignature ||
		info.Payload[4] != protocol.PacketLen || info.Payload[5] != byte(dongle.ReplyGuard/time.Millisecond) {
		return errors.New("py32dongle: incompatible firmware")
	}
	cfg := [6]byte{channel, byte(sf)}
	copy(cfg[2:], rxAddr[:])
	if _, err := d.command(dongle.Configure, cfg[:]); err != nil {
		return err
	}
	for {
		select {
		case <-d.packets:
		default:
			return nil
		}
	}
}

func newDongle(transport io.ReadWriteCloser, sequence uint16) *Dongle {
	d := &Dongle{
		transport:      transport,
		sequence:       sequence,
		packets:        make(chan [protocol.PacketLen]byte, 32),
		ready:          make(chan struct{}, 1),
		done:           make(chan struct{}),
		readDone:       make(chan struct{}),
		commandTimeout: 500 * time.Millisecond,
	}
	go d.readLoop()
	return d
}

func (d *Dongle) Send(dst [4]byte, payload []byte) error {
	if len(payload) != protocol.PacketLen {
		return fmt.Errorf("py32dongle: RF packet length %d, want %d", len(payload), protocol.PacketLen)
	}
	var tx [4 + protocol.PacketLen]byte
	copy(tx[:4], dst[:])
	copy(tx[4:], payload)
	_, err := d.command(dongle.Transmit, tx[:])
	return err
}

func (d *Dongle) ReplyGuard() time.Duration { return dongle.ReplyGuard }

func (d *Dongle) ReceiveReady() <-chan struct{} { return d.ready }

func (d *Dongle) Receive(buf []byte) (int, bool) {
	n, ok, _ := d.ReceiveWithError(buf)
	return n, ok
}

func (d *Dongle) ReceiveWithError(buf []byte) (int, bool, error) {
	if err := d.terminalError(); err != nil {
		return 0, false, err
	}
	if len(buf) < protocol.PacketLen {
		return 0, false, io.ErrShortBuffer
	}
	select {
	case packet := <-d.packets:
		copy(buf, packet[:])
		if len(d.packets) > 0 {
			d.notify()
		}
		return len(packet), true, nil
	default:
		return 0, false, nil
	}
}

func (d *Dongle) command(kind byte, payload []byte) (dongle.Frame, error) {
	d.commandMu.Lock()
	defer d.commandMu.Unlock()
	var empty dongle.Frame
	if len(payload) > dongle.MaxPayload {
		return empty, dongle.ErrFrame
	}
	d.mu.Lock()
	if d.err != nil {
		err := d.err
		d.mu.Unlock()
		return empty, err
	}
	select {
	case <-d.done:
		d.mu.Unlock()
		return empty, ErrClosed
	default:
	}
	d.sequence++
	if d.sequence == 0 {
		d.sequence++
	}
	pending := &pendingCommand{kind: kind | dongle.Response, sequence: d.sequence, reply: make(chan dongle.Frame, 1)}
	d.pending = pending
	d.mu.Unlock()
	defer func() {
		d.mu.Lock()
		d.pending = nil
		d.mu.Unlock()
	}()

	frame := dongle.Frame{Kind: kind, Sequence: pending.sequence, Len: uint8(len(payload))}
	copy(frame.Payload[:], payload)
	var buf [dongle.MaxFrame]byte
	n, err := frame.Encode(buf[:])
	if err != nil {
		return empty, err
	}
	timer := time.NewTimer(d.commandTimeout)
	defer timer.Stop()
	written, err := d.transport.Write(buf[:n])
	if err != nil || written != n {
		if err == nil {
			err = io.ErrShortWrite
		}
		err = fmt.Errorf("py32dongle: bulk OUT: %w", err)
		d.fail(err)
		return empty, err
	}
	select {
	case response := <-pending.reply:
		if err := d.terminalError(); err != nil {
			return empty, err
		}
		if response.Status != dongle.StatusOK {
			return response, &FirmwareError{Status: response.Status}
		}
		if kind != dongle.Hello && response.Len != 0 {
			err := errors.New("py32dongle: unexpected command response payload")
			d.fail(err)
			return empty, err
		}
		return response, nil
	case <-d.done:
		return empty, d.terminalError()
	case <-timer.C:
		d.fail(ErrCommandTimeout)
		return empty, ErrCommandTimeout
	}
}

func (d *Dongle) readLoop() {
	defer close(d.readDone)
	var buf [dongle.MaxFrame]byte
	for {
		select {
		case <-d.done:
			return
		default:
		}
		n, err := d.transport.Read(buf[:])
		if errors.Is(err, syscall.ETIMEDOUT) {
			continue
		}
		if err != nil {
			select {
			case <-d.done:
				return
			default:
			}
			d.fail(fmt.Errorf("py32dongle: bulk IN: %w", err))
			return
		}
		if n < 0 || n > len(buf) {
			d.fail(dongle.ErrFrame)
			return
		}
		frame, err := dongle.Decode(buf[:n])
		if err != nil {
			d.fail(err)
			return
		}
		switch frame.Kind {
		case dongle.Received:
			if frame.Sequence != 0 || frame.Status != dongle.StatusOK || frame.Len != protocol.PacketLen {
				d.fail(errors.New("py32dongle: invalid receive event"))
				return
			}
			var packet [protocol.PacketLen]byte
			copy(packet[:], frame.Payload[:frame.Len])
			select {
			case d.packets <- packet:
				d.notify()
			default:
				d.fail(ErrReceiveOverflow)
				return
			}
		case dongle.Fault:
			if frame.Sequence != 0 || frame.Status == dongle.StatusOK || frame.Len != 0 {
				d.fail(errors.New("py32dongle: invalid fault event"))
			} else {
				d.fail(&FirmwareError{Status: frame.Status})
			}
			return
		default:
			d.mu.Lock()
			pending := d.pending
			matches := pending != nil && frame.Kind == pending.kind && frame.Sequence == pending.sequence
			d.mu.Unlock()
			if !matches {
				d.fail(errors.New("py32dongle: unexpected command completion"))
				return
			}
			select {
			case pending.reply <- frame:
			default:
				d.fail(errors.New("py32dongle: duplicate command completion"))
				return
			}
		}
	}
}

func (d *Dongle) notify() {
	select {
	case d.ready <- struct{}{}:
	default:
	}
}

func (d *Dongle) fail(err error) {
	d.mu.Lock()
	if d.err == nil {
		d.err = err
	}
	d.mu.Unlock()
	d.doneOnce.Do(func() { close(d.done) })
	d.notify()
}

func (d *Dongle) terminalError() error {
	d.mu.Lock()
	err := d.err
	d.mu.Unlock()
	if err != nil {
		return err
	}
	select {
	case <-d.done:
		return ErrClosed
	default:
		return nil
	}
}

func (d *Dongle) Close() error {
	d.closeOnce.Do(func() {
		d.doneOnce.Do(func() { close(d.done) })
		d.closeErr = d.transport.Close()
		<-d.readDone
	})
	return d.closeErr
}
