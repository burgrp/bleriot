//go:build linux

package py32dongle

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"unsafe"

	"github.com/burgrp/bleriot/lib/shared/dongle"
)

type usbDevice struct {
	path        string
	serial      string
	descriptors []byte
}

func Discover() ([]string, error) {
	devices, err := enumerate("/sys/bus/usb/devices", "/dev/bus/usb")
	if err != nil {
		return nil, err
	}
	selectors := make([]string, 0, len(devices))
	for _, dev := range devices {
		selector := dev.serial
		if selector == "" {
			selector = dev.path
		}
		selectors = append(selectors, selector)
	}
	sort.Strings(selectors)
	return selectors, nil
}

func openUSB(selector string) (*usbTransport, error) {
	devices, err := enumerate("/sys/bus/usb/devices", "/dev/bus/usb")
	if err != nil {
		return nil, err
	}
	for _, dev := range devices {
		if selector != "" && selector != dev.serial && selector != dev.path {
			continue
		}
		if err := validateDescriptors(dev.descriptors); err != nil {
			return nil, fmt.Errorf("py32dongle: %s: %w", dev.path, err)
		}
		f, err := os.OpenFile(dev.path, os.O_RDWR, 0)
		if err != nil {
			return nil, fmt.Errorf("py32dongle: open %s: %w", dev.path, err)
		}
		iface := uint32(dongle.USBInterface)
		if err := usbIoctl(f.Fd(), usbClaimInterface, unsafe.Pointer(&iface)); err != nil {
			return nil, errors.Join(fmt.Errorf("py32dongle: claim interface: %w", err), f.Close())
		}
		return &usbTransport{file: f}, nil
	}
	return nil, fmt.Errorf("py32dongle: selector %q: %w", selector, ErrNotFound)
}

func enumerate(base, devBase string) ([]usbDevice, error) {
	entries, err := os.ReadDir(base)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, fmt.Errorf("py32dongle: enumerate USB: %w", err)
	}
	var devices []usbDevice
	for _, entry := range entries {
		dir := filepath.Join(base, entry.Name())
		vendor, err := readUSBNumber(dir, "idVendor", 16)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if vendor != dongle.VendorID {
			continue
		}
		product, err := readUSBNumber(dir, "idProduct", 16)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if product != dongle.ProductID {
			continue
		}
		name, err := readUSBString(dir, "product")
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if name != dongle.USBProduct {
			continue
		}
		descriptors, err := os.ReadFile(filepath.Join(dir, "descriptors"))
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, fmt.Errorf("py32dongle: read descriptors: %w", err)
		}
		serial, err := readUSBString(dir, "serial")
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			return nil, err
		}
		bus, err := readUSBNumber(dir, "busnum", 10)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		device, err := readUSBNumber(dir, "devnum", 10)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		devices = append(devices, usbDevice{
			path:        filepath.Join(devBase, fmt.Sprintf("%03d", bus), fmt.Sprintf("%03d", device)),
			serial:      serial,
			descriptors: descriptors,
		})
	}
	return devices, nil
}

func readUSBString(dir, name string) (string, error) {
	data, err := os.ReadFile(filepath.Join(dir, name))
	if err != nil {
		return "", fmt.Errorf("py32dongle: read %s: %w", filepath.Join(dir, name), err)
	}
	return strings.TrimSpace(string(data)), nil
}

func readUSBNumber(dir, name string, base int) (uint64, error) {
	text, err := readUSBString(dir, name)
	if err != nil {
		return 0, err
	}
	number, err := strconv.ParseUint(text, base, 16)
	if err != nil {
		return 0, fmt.Errorf("py32dongle: parse %s: %w", filepath.Join(dir, name), err)
	}
	return number, nil
}

func validateDescriptors(data []byte) error {
	var active, found, in, out bool
	for len(data) > 0 {
		if len(data) < 2 || data[0] < 2 || int(data[0]) > len(data) {
			return errors.New("invalid USB descriptor length")
		}
		desc := data[:data[0]]
		data = data[data[0]:]
		switch desc[1] {
		case 4:
			if len(desc) < 9 {
				return errors.New("short USB interface descriptor")
			}
			if active && (!in || !out) {
				return errors.New("incomplete USB bulk interface")
			}
			active = desc[2] == dongle.USBInterface && desc[3] == 0 &&
				desc[4] == 2 && desc[5] == 0xff && desc[6] == dongle.USBSubclass &&
				desc[7] == dongle.Version
			if found && active {
				return errors.New("duplicate USB bulk interface")
			}
			found = found || active
		case 5:
			if !active {
				continue
			}
			if len(desc) < 7 || desc[3]&3 != 2 ||
				uint16(desc[4])|uint16(desc[5])<<8 != dongle.MaxFrame {
				return errors.New("invalid USB bulk endpoint")
			}
			switch desc[2] {
			case dongle.EndpointIn:
				if in {
					return errors.New("duplicate USB IN endpoint")
				}
				in = true
			case dongle.EndpointOut:
				if out {
					return errors.New("duplicate USB OUT endpoint")
				}
				out = true
			default:
				return errors.New("unexpected USB endpoint")
			}
		}
	}
	if !found || !in || !out {
		return errors.New("missing BleRiot USB bulk interface")
	}
	return nil
}

type usbBulkTransfer struct {
	endpoint uint32
	length   uint32
	timeout  uint32
	data     unsafe.Pointer
}

const (
	usbClaimInterface   = uintptr(2<<30 | 4<<16 | 'U'<<8 | 15)
	usbReleaseInterface = uintptr(2<<30 | 4<<16 | 'U'<<8 | 16)
	usbBulk             = uintptr(3<<30 | unsafe.Sizeof(usbBulkTransfer{})<<16 | 'U'<<8 | 2)
)

type usbTransport struct {
	file   *os.File
	mu     sync.RWMutex
	closed bool
}

func usbIoctl(fd, request uintptr, data unsafe.Pointer) error {
	_, _, errno := syscall.Syscall(syscall.SYS_IOCTL, fd, request, uintptr(data))
	runtime.KeepAlive(data)
	if errno != 0 {
		return errno
	}
	return nil
}

func (t *usbTransport) transfer(ep uint32, buf []byte) (int, error) {
	if len(buf) == 0 {
		return 0, dongle.ErrBuffer
	}
	t.mu.RLock()
	defer t.mu.RUnlock()
	if t.closed {
		return 0, ErrClosed
	}
	req := usbBulkTransfer{
		endpoint: ep,
		length:   uint32(len(buf)),
		timeout:  100,
		data:     unsafe.Pointer(&buf[0]),
	}
	n, _, errno := syscall.Syscall(syscall.SYS_IOCTL, t.file.Fd(), usbBulk, uintptr(unsafe.Pointer(&req)))
	runtime.KeepAlive(buf)
	runtime.KeepAlive(&req)
	if errno != 0 {
		return 0, errno
	}
	return int(n), nil
}

func (t *usbTransport) Read(buf []byte) (int, error) {
	return t.transfer(dongle.EndpointIn, buf)
}

func (t *usbTransport) Write(buf []byte) (int, error) {
	return t.transfer(dongle.EndpointOut, buf)
}

func (t *usbTransport) Close() error {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.closed {
		return nil
	}
	t.closed = true
	iface := uint32(dongle.USBInterface)
	err := usbIoctl(t.file.Fd(), usbReleaseInterface, unsafe.Pointer(&iface))
	if errors.Is(err, syscall.ENODEV) {
		err = nil
	}
	return errors.Join(err, t.file.Close())
}
