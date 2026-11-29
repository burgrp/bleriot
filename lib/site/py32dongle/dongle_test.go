package py32dongle

import (
	"bytes"
	"errors"
	"io"
	"sync"
	"testing"
	"time"

	"github.com/burgrp/bleriot/lib/shared/dongle"
	"github.com/burgrp/bleriot/lib/shared/protocol"
)

type fakeUSB struct {
	in         chan []byte
	out        chan []byte
	done       chan struct{}
	once       sync.Once
	writeErr   error
	shortWrite bool
}

func newFakeUSB() *fakeUSB {
	return &fakeUSB{
		in:   make(chan []byte, 64),
		out:  make(chan []byte, 8),
		done: make(chan struct{}),
	}
}

func (f *fakeUSB) Read(buf []byte) (int, error) {
	select {
	case data := <-f.in:
		return copy(buf, data), nil
	case <-f.done:
		return 0, io.EOF
	}
}

func (f *fakeUSB) Write(buf []byte) (int, error) {
	if f.writeErr != nil {
		return 0, f.writeErr
	}
	select {
	case f.out <- append([]byte(nil), buf...):
	case <-f.done:
		return 0, io.ErrClosedPipe
	}
	if f.shortWrite {
		return len(buf) - 1, nil
	}
	return len(buf), nil
}

func (f *fakeUSB) Close() error {
	f.once.Do(func() { close(f.done) })
	return nil
}

func enqueueFrame(t *testing.T, usb *fakeUSB, frame dongle.Frame) {
	t.Helper()
	var buf [dongle.MaxFrame]byte
	n, err := frame.Encode(buf[:])
	if err != nil {
		t.Fatal(err)
	}
	usb.in <- append([]byte(nil), buf[:n]...)
}

func awaitSend(t *testing.T, usb *fakeUSB) dongle.Frame {
	t.Helper()
	select {
	case data := <-usb.out:
		frame, err := dongle.Decode(data)
		if err != nil {
			t.Fatal(err)
		}
		return frame
	case <-time.After(time.Second):
		t.Fatal("no bulk OUT command")
		return dongle.Frame{}
	}
}

func awaitResult(t *testing.T, result <-chan error) error {
	t.Helper()
	select {
	case err := <-result:
		return err
	case <-time.After(time.Second):
		t.Fatal("command did not finish")
		return nil
	}
}

func TestInitializationNegotiatesFirmwareAndConfiguresRadio(t *testing.T) {
	usb := newFakeUSB()
	d := newDongle(usb, 0)
	t.Cleanup(func() { d.Close() })
	result := make(chan error, 1)
	go func() { result <- d.initialize(38, 1, [4]byte{1, 2, 3, 4}) }()
	hello := awaitSend(t, usb)
	if hello.Kind != dongle.Hello || hello.Len != 0 {
		t.Fatalf("first command = %+v", hello)
	}
	info := dongle.Frame{Kind: dongle.Hello | dongle.Response, Sequence: hello.Sequence, Len: 6}
	copy(info.Payload[:], []byte{'P', 'Y', '3', '2', protocol.PacketLen, 1})
	enqueueFrame(t, usb, info)
	cfg := awaitSend(t, usb)
	if cfg.Kind != dongle.Configure || cfg.Len != 6 || !bytes.Equal(cfg.Payload[:6], []byte{38, 1, 1, 2, 3, 4}) {
		t.Fatalf("configuration = %+v", cfg)
	}
	enqueueFrame(t, usb, dongle.Frame{Kind: cfg.Kind | dongle.Response, Sequence: cfg.Sequence})
	if err := awaitResult(t, result); err != nil {
		t.Fatal(err)
	}
}

func TestIncompatibleFirmwareCannotConfigureRadio(t *testing.T) {
	usb := newFakeUSB()
	d := newDongle(usb, 0)
	t.Cleanup(func() { d.Close() })
	result := make(chan error, 1)
	go func() { result <- d.initialize(37, 0, [4]byte{1}) }()
	hello := awaitSend(t, usb)
	info := dongle.Frame{Kind: dongle.Hello | dongle.Response, Sequence: hello.Sequence, Len: 6}
	copy(info.Payload[:], []byte{'P', 'Y', '3', '2', protocol.PacketLen, 20})
	enqueueFrame(t, usb, info)
	if err := awaitResult(t, result); err == nil {
		t.Fatal("incompatible guard was accepted")
	}
	select {
	case cfg := <-usb.out:
		t.Fatalf("incompatible firmware received configuration: %x", cfg)
	default:
	}
}

func TestSendUsesOneBulkCommandAndAcceptsInterleavedReceive(t *testing.T) {
	usb := newFakeUSB()
	d := newDongle(usb, 0xffff)
	t.Cleanup(func() { d.Close() })
	dst := [4]byte{4, 3, 2, 1}
	payload := bytes.Repeat([]byte{0xa5}, protocol.PacketLen)
	result := make(chan error, 1)
	go func() { result <- d.Send(dst, payload) }()
	command := awaitSend(t, usb)
	if command.Kind != dongle.Transmit || command.Sequence != 1 || command.Len != 17 ||
		!bytes.Equal(command.Payload[:4], dst[:]) || !bytes.Equal(command.Payload[4:17], payload) {
		t.Fatalf("TX command = %+v", command)
	}

	event := dongle.Frame{Kind: dongle.Received, Len: protocol.PacketLen}
	copy(event.Payload[:], payload)
	enqueueFrame(t, usb, event)
	select {
	case <-d.ReceiveReady():
	case <-time.After(time.Second):
		t.Fatal("no receive notification")
	}
	select {
	case err := <-result:
		t.Fatalf("Send finished before TX completion: %v", err)
	default:
	}
	buf := make([]byte, protocol.PacketLen)
	if n, ok, err := d.ReceiveWithError(buf); err != nil || !ok || n != len(buf) || !bytes.Equal(buf, payload) {
		t.Fatalf("Receive = %d, %v, %v, %x", n, ok, err, buf)
	}
	enqueueFrame(t, usb, dongle.Frame{Kind: command.Kind | dongle.Response, Sequence: command.Sequence})
	if err := awaitResult(t, result); err != nil {
		t.Fatal(err)
	}
	select {
	case extra := <-usb.out:
		t.Fatalf("TX/RX issued an extra bulk OUT command: %x", extra)
	default:
	}
}

func TestCommandFailureIsExplicit(t *testing.T) {
	for _, name := range []string{"firmware", "sequence", "timeout", "short write", "write error"} {
		t.Run(name, func(t *testing.T) {
			usb := newFakeUSB()
			if name == "short write" {
				usb.shortWrite = true
			}
			if name == "write error" {
				usb.writeErr = io.ErrClosedPipe
			}
			d := newDongle(usb, 0)
			d.commandTimeout = 20 * time.Millisecond
			t.Cleanup(func() { d.Close() })
			result := make(chan error, 1)
			go func() { result <- d.Send([4]byte{1}, make([]byte, protocol.PacketLen)) }()
			if name != "write error" {
				command := awaitSend(t, usb)
				response := dongle.Frame{Kind: command.Kind | dongle.Response, Sequence: command.Sequence}
				switch name {
				case "firmware":
					response.Status = dongle.StatusRadio
					enqueueFrame(t, usb, response)
				case "sequence":
					response.Sequence++
					enqueueFrame(t, usb, response)
				}
			}
			err := awaitResult(t, result)
			if err == nil {
				t.Fatal("command failure returned success")
			}
			switch name {
			case "firmware":
				var firmwareErr *FirmwareError
				if !errors.As(err, &firmwareErr) || firmwareErr.Status != dongle.StatusRadio {
					t.Fatalf("firmware error = %v", err)
				}
			case "timeout":
				if !errors.Is(err, ErrCommandTimeout) {
					t.Fatalf("timeout error = %v", err)
				}
			case "short write":
				if !errors.Is(err, io.ErrShortWrite) {
					t.Fatalf("short write error = %v", err)
				}
			case "write error":
				if !errors.Is(err, io.ErrClosedPipe) {
					t.Fatalf("write error = %v", err)
				}
			}
		})
	}
}

func TestReceiveFailureWakesSupervisor(t *testing.T) {
	for _, name := range []string{"overflow", "malformed", "firmware fault"} {
		t.Run(name, func(t *testing.T) {
			usb := newFakeUSB()
			d := newDongle(usb, 0)
			t.Cleanup(func() { d.Close() })
			switch name {
			case "overflow":
				for range cap(d.packets) + 1 {
					enqueueFrame(t, usb, dongle.Frame{Kind: dongle.Received, Len: protocol.PacketLen})
				}
			case "malformed":
				usb.in <- []byte{'B', 'R'}
			case "firmware fault":
				enqueueFrame(t, usb, dongle.Frame{Kind: dongle.Fault, Status: dongle.StatusRadio})
			}
			select {
			case <-d.readDone:
			case <-time.After(time.Second):
				t.Fatal("reader did not stop after receive failure")
			}
			select {
			case <-d.ReceiveReady():
			default:
				t.Fatal("failure did not notify the receive loop")
			}
			if _, _, err := d.ReceiveWithError(make([]byte, protocol.PacketLen)); err == nil {
				t.Fatal("receive failure was lost")
			} else if name == "overflow" && !errors.Is(err, ErrReceiveOverflow) {
				t.Fatalf("overflow error = %v", err)
			}
		})
	}
}

func TestCloseUnblocksCommand(t *testing.T) {
	usb := newFakeUSB()
	d := newDongle(usb, 0)
	result := make(chan error, 1)
	go func() { result <- d.Send([4]byte{1}, make([]byte, protocol.PacketLen)) }()
	awaitSend(t, usb)
	if err := d.Close(); err != nil {
		t.Fatal(err)
	}
	if err := awaitResult(t, result); !errors.Is(err, ErrClosed) {
		t.Fatalf("Send after Close = %v", err)
	}
	if err := d.Close(); err != nil {
		t.Fatal(err)
	}
}
