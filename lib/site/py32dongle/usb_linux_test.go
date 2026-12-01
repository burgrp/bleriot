//go:build linux

package py32dongle

import (
	"errors"
	"os"
	"path/filepath"
	"sync"
	"syscall"
	"testing"

	"github.com/burgrp/bleriot/lib/shared/dongle"
)

func TestUSBTransportConcurrentClose(t *testing.T) {
	file, err := os.CreateTemp(t.TempDir(), "usb-handle")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := file.Close(); err != nil && !errors.Is(err, os.ErrClosed) {
			t.Error(err)
		}
	})
	transport := &usbTransport{file: file}
	const workers = 16
	start := make(chan struct{})
	ready := make(chan struct{}, workers)
	var wg sync.WaitGroup
	for worker := range workers {
		wg.Add(1)
		go func() {
			defer wg.Done()
			<-start
			var buf [64]byte
			for i := 0; i < 32; i++ {
				var err error
				if worker%2 == 0 {
					_, err = transport.Read(buf[:])
				} else {
					_, err = transport.Write(buf[:])
				}
				if i == 0 {
					ready <- struct{}{}
				}
				if !errors.Is(err, syscall.ENOTTY) && !errors.Is(err, ErrClosed) {
					t.Errorf("transfer on non-USB handle = %v", err)
					return
				}
			}
		}()
	}
	close(start)
	for range workers {
		<-ready
	}
	if err := transport.Close(); !errors.Is(err, syscall.ENOTTY) {
		t.Errorf("release on non-USB handle = %v", err)
	}
	wg.Wait()
	if _, err := transport.Read(make([]byte, 64)); !errors.Is(err, ErrClosed) {
		t.Fatalf("read after Close = %v", err)
	}
	if _, err := file.Stat(); !errors.Is(err, os.ErrClosed) {
		t.Fatalf("underlying handle remains open: %v", err)
	}
}

func bulkDescriptors() []byte {
	return []byte{
		9, 2, 32, 0, 1, 1, 0, 0x80, 50,
		9, 4, 0, 0, 2, 0xff, dongle.USBSubclass, dongle.Version, 0,
		7, 5, dongle.EndpointOut, 2, 64, 0, 0,
		7, 5, dongle.EndpointIn, 2, 64, 0, 0,
	}
}

func TestUSBInterfaceValidation(t *testing.T) {
	valid := bulkDescriptors()
	if err := validateDescriptors(valid); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name   string
		mutate func([]byte) []byte
	}{
		{"truncated", func(b []byte) []byte { return b[:len(b)-1] }},
		{"wrong protocol", func(b []byte) []byte { b[16]++; return b }},
		{"wrong direction", func(b []byte) []byte { b[27] = 2; return b }},
		{"HID endpoint", func(b []byte) []byte { b[21] = 3; return b }},
		{"wrong packet size", func(b []byte) []byte { b[22] = 32; return b }},
		{"duplicate endpoint", func(b []byte) []byte { b[27] = dongle.EndpointOut; return b }},
		{"missing endpoint", func(b []byte) []byte { return b[:25] }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if err := validateDescriptors(tc.mutate(append([]byte(nil), valid...))); err == nil {
				t.Fatal("invalid interface accepted")
			}
		})
	}
}

func TestDiscoveryRejectsOtherProductsWithSameVIDPID(t *testing.T) {
	base := t.TempDir()
	for _, tc := range []struct {
		dir, product, serial string
	}{
		{"1-1", dongle.USBProduct, "PY32-1234"},
		{"1-2", "Another product", "OTHER"},
		{"1-3", dongle.USBProduct, "INCOMPATIBLE"},
	} {
		dir := filepath.Join(base, tc.dir)
		if err := os.Mkdir(dir, 0o755); err != nil {
			t.Fatal(err)
		}
		for name, value := range map[string]string{
			"idVendor": "1209", "idProduct": "7071", "product": tc.product,
			"serial": tc.serial, "busnum": "1", "devnum": "7",
		} {
			if err := os.WriteFile(filepath.Join(dir, name), []byte(value+"\n"), 0o644); err != nil {
				t.Fatal(err)
			}
		}
		descriptors := bulkDescriptors()
		if tc.serial == "INCOMPATIBLE" {
			descriptors[16]++
		}
		if err := os.WriteFile(filepath.Join(dir, "descriptors"), descriptors, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.Mkdir(filepath.Join(base, "1-1:1.0"), 0o755); err != nil {
		t.Fatal(err)
	}
	devices, err := enumerate(base, "/dev/bus/usb")
	if err != nil {
		t.Fatal(err)
	}
	if len(devices) != 2 || devices[0].serial != "PY32-1234" || devices[0].path != "/dev/bus/usb/001/007" {
		t.Fatalf("discovered devices = %+v", devices)
	}
	if devices[1].serial != "INCOMPATIBLE" || validateDescriptors(devices[1].descriptors) == nil {
		t.Fatal("incompatible firmware must fail at open, not block discovery of other dongles")
	}
}
