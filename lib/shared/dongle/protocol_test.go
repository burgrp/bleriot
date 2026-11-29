package dongle

import (
	"bytes"
	"errors"
	"testing"
)

func TestTransmitFrame(t *testing.T) {
	frame := Frame{Kind: Transmit, Sequence: 0x1234, Len: 17}
	for i := range frame.Payload[:frame.Len] {
		frame.Payload[i] = byte(i + 1)
	}
	var buf [MaxFrame]byte
	n, err := frame.Encode(buf[:])
	if err != nil {
		t.Fatal(err)
	}
	want := append([]byte{'B', 'R', 1, 3, 0x34, 0x12, 17, 0}, frame.Payload[:17]...)
	if n != 25 || !bytes.Equal(buf[:n], want) {
		t.Fatalf("wire frame = %x, want %x", buf[:n], want)
	}
	got, err := Decode(buf[:n])
	if err != nil || got != frame {
		t.Fatalf("Decode = %+v, %v; want %+v", got, err, frame)
	}
}

func TestFrameBounds(t *testing.T) {
	for _, length := range []uint8{0, MaxPayload} {
		frame := Frame{Kind: Hello | Response, Sequence: 1, Len: length}
		var buf [MaxFrame]byte
		n, err := frame.Encode(buf[:])
		if err != nil {
			t.Fatal(err)
		}
		if _, err := Decode(buf[:n]); err != nil {
			t.Fatalf("length %d: %v", length, err)
		}
		if _, err := frame.Encode(buf[:n-1]); !errors.Is(err, ErrBuffer) {
			t.Fatalf("short output: %v", err)
		}
	}
	frame := Frame{Len: MaxPayload + 1}
	if _, err := frame.Encode(make([]byte, MaxFrame+1)); !errors.Is(err, ErrFrame) {
		t.Fatalf("oversized payload: %v", err)
	}
}

func TestRejectMalformedFrame(t *testing.T) {
	valid := []byte{'B', 'R', Version, Hello, 1, 0, 0, 0}
	for _, tc := range []struct {
		name string
		data []byte
		want error
	}{
		{"short", valid[:7], ErrFrame},
		{"magic", []byte{'X', 'R', Version, Hello, 1, 0, 0, 0}, ErrFrame},
		{"version", []byte{'B', 'R', Version + 1, Hello, 1, 0, 0, 0}, ErrVersion},
		{"truncated payload", []byte{'B', 'R', Version, Hello, 1, 0, 1, 0}, ErrFrame},
		{"trailing bytes", append(append([]byte(nil), valid...), 0), ErrFrame},
		{"unknown status", []byte{'B', 'R', Version, Hello, 1, 0, 0, 255}, ErrFrame},
		{"oversized", make([]byte, MaxFrame+1), ErrFrame},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := Decode(tc.data); !errors.Is(err, tc.want) {
				t.Fatalf("Decode = %v, want %v", err, tc.want)
			}
		})
	}
}
