package main

import (
	"errors"
	"testing"
)

func TestSerialFromUID(t *testing.T) {
	for _, tc := range []struct {
		name string
		uid  []byte
		want string
	}{
		{"complete UID", []byte{0x67, 0x45, 0x23, 0x01, 0xef, 0xcd, 0xab, 0x89, 0xdf, 0x9b, 0x57, 0x13}, "67452301EFCDAB89DF9B5713"},
		{"zero and erased individual words", []byte{0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 1, 0, 0, 0}, "00000000FFFFFFFF01000000"},
		{"leading zeros", []byte{1, 0, 0, 0, 0x10, 0, 0, 0, 0, 1, 0, 0}, "010000001000000000010000"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := serialFromUID(tc.uid)
			if err != nil || got != tc.want {
				t.Fatalf("serialFromUID = %q, %v; want %q", got, err, tc.want)
			}
		})
	}
}

func TestSerialRejectsInvalidUID(t *testing.T) {
	for _, uid := range [][]byte{
		nil,
		make([]byte, 11),
		make([]byte, 13),
		make([]byte, 12),
		{0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff},
	} {
		if got, err := serialFromUID(uid); got != "" || !errors.Is(err, errInvalidUID) {
			t.Fatalf("serialFromUID(%x) = %q, %v; want an explicit error", uid, got, err)
		}
	}
}

func TestSerialPreservesEveryUIDBit(t *testing.T) {
	seen := make(map[string]bool)
	for bit := range 96 {
		var uid [12]byte
		uid[bit/8] = 1 << (bit % 8)
		serial, err := serialFromUID(uid[:])
		if err != nil {
			t.Fatal(err)
		}
		if seen[serial] {
			t.Fatalf("UID bit %d does not produce a distinct serial", bit)
		}
		seen[serial] = true
	}
}
