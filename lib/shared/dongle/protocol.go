// Package dongle defines the packet interface shared by USB dongles and hosts.
package dongle

import (
	"errors"
	"time"
)

const (
	Version    = 1
	HeaderLen  = 8
	MaxFrame   = 64
	MaxPayload = MaxFrame - HeaderLen

	Hello     byte = 1
	Configure byte = 2
	Transmit  byte = 3
	Received  byte = 0x40
	Fault     byte = 0x41
	Response  byte = 0x80

	HelloSignature = "PY32"
	HelloLen       = 6
	ReplyGuard     = time.Millisecond

	// PID allocation must be approved before devices are distributed.
	VendorID     = 0x1209
	ProductID    = 0x7071
	USBProduct   = "BleRiot PY32F403"
	USBInterface = 0
	USBSubclass  = 0x42
	EndpointOut  = 0x01
	EndpointIn   = 0x82
)

type Status byte

const (
	StatusOK Status = iota
	StatusInvalid
	StatusRadio
	StatusNotConfigured
	StatusOverflow
	StatusVersion
)

func (s Status) String() string {
	switch s {
	case StatusOK:
		return "success"
	case StatusInvalid:
		return "invalid command"
	case StatusRadio:
		return "radio failure"
	case StatusNotConfigured:
		return "radio not configured"
	case StatusOverflow:
		return "receive queue overflow"
	case StatusVersion:
		return "unsupported protocol version"
	default:
		return "unknown status"
	}
}

var (
	ErrFrame   = errors.New("dongle: invalid frame")
	ErrVersion = errors.New("dongle: unsupported protocol version")
	ErrBuffer  = errors.New("dongle: frame buffer too small")
)

type Frame struct {
	Kind     byte
	Sequence uint16
	Status   Status
	Len      uint8
	Payload  [MaxPayload]byte
}

// Encode writes one frame. Each frame occupies one USB bulk packet.
func (f *Frame) Encode(buf []byte) (int, error) {
	if f.Len > MaxPayload || f.Status > StatusVersion {
		return 0, ErrFrame
	}
	n := HeaderLen + int(f.Len)
	if len(buf) < n {
		return 0, ErrBuffer
	}
	buf[0], buf[1], buf[2], buf[3] = 'B', 'R', Version, f.Kind
	buf[4], buf[5] = byte(f.Sequence), byte(f.Sequence>>8)
	buf[6], buf[7] = f.Len, byte(f.Status)
	copy(buf[HeaderLen:n], f.Payload[:f.Len])
	return n, nil
}

func Decode(buf []byte) (Frame, error) {
	var f Frame
	if len(buf) < HeaderLen || len(buf) > MaxFrame || buf[0] != 'B' || buf[1] != 'R' {
		return f, ErrFrame
	}
	if buf[2] != Version {
		return f, ErrVersion
	}
	if int(buf[6])+HeaderLen != len(buf) || Status(buf[7]) > StatusVersion {
		return f, ErrFrame
	}
	f.Kind = buf[3]
	f.Sequence = uint16(buf[4]) | uint16(buf[5])<<8
	f.Len = buf[6]
	f.Status = Status(buf[7])
	copy(f.Payload[:], buf[HeaderLen:])
	return f, nil
}
