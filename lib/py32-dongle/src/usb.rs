//! Linux USB device filesystem access for the dongle.
//!
//! The dongle uses `/dev/bus/usb` through usbfs ioctls: no hidraw, HID
//! reports, or libusb. Discovery reads `/sys/bus/usb/devices`.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::path::Path;
use std::sync::RwLock;

use bleriot_shared::dongle::{
    ENDPOINT_IN, ENDPOINT_OUT, MAX_FRAME, PRODUCT_ID, USB_INTERFACE, USB_PRODUCT, USB_SUBCLASS,
    VENDOR_ID, VERSION,
};

use crate::{Error, Transport};

const SYS_USB_DEVICES: &str = "/sys/bus/usb/devices";
const DEV_USB: &str = "/dev/bus/usb";
// Bulk transfer timeout in milliseconds; a read that times out is retried.
const TRANSFER_TIMEOUT_MS: u32 = 100;

#[repr(C)]
struct BulkTransfer {
    endpoint: u32,
    length: u32,
    timeout: u32,
    data: *mut libc::c_void,
}

const fn ioc(direction: u64, number: u64, size: u64) -> u64 {
    (direction << 30) | (size << 16) | ((b'U' as u64) << 8) | number
}

const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;
const USBDEVFS_BULK: u64 = ioc(IOC_READ | IOC_WRITE, 2, size_of::<BulkTransfer>() as u64);
const USBDEVFS_CLAIMINTERFACE: u64 = ioc(IOC_READ, 15, size_of::<u32>() as u64);
const USBDEVFS_RELEASEINTERFACE: u64 = ioc(IOC_READ, 16, size_of::<u32>() as u64);

fn ioctl(fd: libc::c_int, request: u64, argument: *mut libc::c_void) -> io::Result<libc::c_int> {
    // SAFETY: `fd` is an open descriptor owned by the caller, and `argument`
    // points to a live value of the layout the request expects for the duration
    // of the call.
    let result = unsafe { libc::ioctl(fd, request as _, argument) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// A claimed usbfs interface. Close waits for active transfers to end before
/// it releases the interface and closes the handle.
pub struct UsbTransport {
    file: RwLock<Option<File>>,
}

impl UsbTransport {
    /// Wraps an open usbfs handle whose interface is already claimed.
    pub fn new(file: File) -> UsbTransport {
        UsbTransport {
            file: RwLock::new(Some(file)),
        }
    }

    fn transfer(&self, endpoint: u8, data: *mut u8, length: usize) -> io::Result<usize> {
        if length == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frame buffer too small",
            ));
        }
        let file = self.file.read().unwrap();
        let Some(file) = file.as_ref() else {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "dongle closed"));
        };
        let mut request = BulkTransfer {
            endpoint: u32::from(endpoint),
            length: length as u32,
            timeout: TRANSFER_TIMEOUT_MS,
            data: data.cast(),
        };
        let transferred = ioctl(file.as_raw_fd(), USBDEVFS_BULK, (&raw mut request).cast())?;
        Ok(transferred as usize)
    }
}

impl Transport for UsbTransport {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.transfer(ENDPOINT_IN, buf.as_mut_ptr(), buf.len())
    }

    fn write(&self, buf: &[u8]) -> io::Result<usize> {
        // An OUT transfer only reads from the buffer.
        self.transfer(ENDPOINT_OUT, buf.as_ptr().cast_mut(), buf.len())
    }

    fn close(&self) -> io::Result<()> {
        let mut file = self.file.write().unwrap();
        let Some(file) = file.take() else {
            return Ok(());
        };
        let mut interface = u32::from(USB_INTERFACE);
        let released = match ioctl(
            file.as_raw_fd(),
            USBDEVFS_RELEASEINTERFACE,
            (&raw mut interface).cast(),
        ) {
            Err(err) if err.raw_os_error() == Some(libc::ENODEV) => Ok(()),
            other => other.map(|_| ()),
        };
        let fd = file.into_raw_fd();
        // SAFETY: `fd` came from `into_raw_fd`, so this is its only owner.
        let closed = if unsafe { libc::close(fd) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        released.and(closed)
    }
}

struct UsbDevice {
    path: String,
    serial: String,
    descriptors: Vec<u8>,
}

/// Lists connected dongles as selectors: the USB serial, or the
/// `/dev/bus/usb` path when the serial is empty.
pub fn discover() -> Result<Vec<String>, Error> {
    let mut selectors: Vec<String> = enumerate(Path::new(SYS_USB_DEVICES), DEV_USB)?
        .into_iter()
        .map(|device| {
            if device.serial.is_empty() {
                device.path
            } else {
                device.serial
            }
        })
        .collect();
    selectors.sort();
    Ok(selectors)
}

pub(crate) fn open(selector: &str) -> Result<UsbTransport, Error> {
    for device in enumerate(Path::new(SYS_USB_DEVICES), DEV_USB)? {
        if !selector.is_empty() && selector != device.serial && selector != device.path {
            continue;
        }
        validate_descriptors(&device.descriptors)
            .map_err(|reason| Error::Usb(format!("{}: {reason}", device.path)))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&device.path)
            .map_err(|err| Error::Usb(format!("failed to open {}: {err}", device.path)))?;
        let mut interface = u32::from(USB_INTERFACE);
        ioctl(
            file.as_raw_fd(),
            USBDEVFS_CLAIMINTERFACE,
            (&raw mut interface).cast(),
        )
        .map_err(|err| Error::Usb(format!("failed to claim interface: {err}")))?;
        return Ok(UsbTransport::new(file));
    }
    Err(Error::SelectorNotFound(selector.to_string()))
}

enum Read<T> {
    Missing,
    Found(T),
}

fn read_string(dir: &Path, name: &str) -> Result<Read<String>, Error> {
    let path = dir.join(name);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(Read::Found(text.trim().to_string())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Read::Missing),
        Err(err) => Err(Error::Usb(format!(
            "failed to read {}: {err}",
            path.display()
        ))),
    }
}

fn read_number(dir: &Path, name: &str, radix: u32) -> Result<Read<u16>, Error> {
    let Read::Found(text) = read_string(dir, name)? else {
        return Ok(Read::Missing);
    };
    u16::from_str_radix(&text, radix)
        .map(Read::Found)
        .map_err(|err| {
            Error::Usb(format!(
                "failed to parse {}: {err}",
                dir.join(name).display()
            ))
        })
}

macro_rules! found_or_skip {
    ($read:expr) => {
        match $read? {
            Read::Found(value) => value,
            Read::Missing => continue,
        }
    };
}

// Lists devices with the BleRiot vendor, product, and product string, in
// directory-name order. Descriptor checks happen at open, so an incompatible
// firmware cannot hide other dongles.
fn enumerate(base: &Path, dev_base: &str) -> Result<Vec<UsbDevice>, Error> {
    let entries = match fs::read_dir(base) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(Error::Usb(format!(
                "failed to enumerate USB devices: {err}"
            )));
        }
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()
        .map_err(|err| Error::Usb(format!("failed to enumerate USB devices: {err}")))?;
    names.sort();
    let mut devices = Vec::new();
    for name in names {
        let dir = base.join(&name);
        if found_or_skip!(read_number(&dir, "idVendor", 16)) != VENDOR_ID {
            continue;
        }
        if found_or_skip!(read_number(&dir, "idProduct", 16)) != PRODUCT_ID {
            continue;
        }
        if found_or_skip!(read_string(&dir, "product")) != USB_PRODUCT {
            continue;
        }
        let descriptors = match fs::read(dir.join("descriptors")) {
            Ok(descriptors) => descriptors,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(Error::Usb(format!("failed to read descriptors: {err}"))),
        };
        let serial = match read_string(&dir, "serial")? {
            Read::Found(serial) => serial,
            Read::Missing => String::new(),
        };
        let bus = found_or_skip!(read_number(&dir, "busnum", 10));
        let device = found_or_skip!(read_number(&dir, "devnum", 10));
        devices.push(UsbDevice {
            path: format!("{dev_base}/{bus:03}/{device:03}"),
            serial,
            descriptors,
        });
    }
    Ok(devices)
}

/// Checks that a device's descriptors contain exactly one BleRiot vendor
/// interface with one 64-byte bulk IN and one 64-byte bulk OUT endpoint.
pub fn validate_descriptors(mut data: &[u8]) -> Result<(), &'static str> {
    let (mut active, mut found, mut bulk_in, mut bulk_out) = (false, false, false, false);
    while !data.is_empty() {
        if data.len() < 2 || data[0] < 2 || usize::from(data[0]) > data.len() {
            return Err("invalid USB descriptor length");
        }
        let (descriptor, rest) = data.split_at(usize::from(data[0]));
        data = rest;
        match descriptor[1] {
            4 => {
                if descriptor.len() < 9 {
                    return Err("short USB interface descriptor");
                }
                if active && (!bulk_in || !bulk_out) {
                    return Err("incomplete USB bulk interface");
                }
                active = descriptor[2] == USB_INTERFACE
                    && descriptor[3] == 0
                    && descriptor[4] == 2
                    && descriptor[5] == 0xff
                    && descriptor[6] == USB_SUBCLASS
                    && descriptor[7] == VERSION;
                if found && active {
                    return Err("duplicate USB bulk interface");
                }
                found |= active;
            }
            5 => {
                if !active {
                    continue;
                }
                if descriptor.len() < 7
                    || descriptor[3] & 3 != 2
                    || usize::from(u16::from_le_bytes([descriptor[4], descriptor[5]])) != MAX_FRAME
                {
                    return Err("invalid USB bulk endpoint");
                }
                match descriptor[2] {
                    ENDPOINT_IN if bulk_in => return Err("duplicate USB IN endpoint"),
                    ENDPOINT_IN => bulk_in = true,
                    ENDPOINT_OUT if bulk_out => return Err("duplicate USB OUT endpoint"),
                    ENDPOINT_OUT => bulk_out = true,
                    _ => return Err("unexpected USB endpoint"),
                }
            }
            _ => {}
        }
    }
    if !found || !bulk_in || !bulk_out {
        return Err("missing BleRiot USB bulk interface");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn bulk_descriptors() -> Vec<u8> {
        vec![
            9,
            2,
            32,
            0,
            1,
            1,
            0,
            0x80,
            50, //
            9,
            4,
            0,
            0,
            2,
            0xff,
            USB_SUBCLASS,
            VERSION,
            0, //
            7,
            5,
            ENDPOINT_OUT,
            2,
            64,
            0,
            0, //
            7,
            5,
            ENDPOINT_IN,
            2,
            64,
            0,
            0,
        ]
    }

    #[test]
    fn ioctl_numbers_match_linux() {
        assert_eq!(USBDEVFS_CLAIMINTERFACE, 0x8004_550F);
        assert_eq!(USBDEVFS_RELEASEINTERFACE, 0x8004_5510);
        if size_of::<usize>() == 8 {
            assert_eq!(USBDEVFS_BULK, 0xC018_5502);
        }
    }

    #[test]
    fn concurrent_close() {
        let dir = std::env::temp_dir().join(format!("bleriot-usb-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("usb-handle");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let transport = Arc::new(UsbTransport::new(file));
        const WORKERS: usize = 16;
        let started = Arc::new(Barrier::new(WORKERS + 1));
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let transport = transport.clone();
                let started = started.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 64];
                    for attempt in 0..32 {
                        let result = if worker % 2 == 0 {
                            transport.read(&mut buf)
                        } else {
                            transport.write(&buf)
                        };
                        if attempt == 0 {
                            started.wait();
                        }
                        let err = result.unwrap_err();
                        assert!(
                            err.raw_os_error() == Some(libc::ENOTTY)
                                || err.kind() == io::ErrorKind::NotConnected,
                            "transfer on a non-USB handle = {err}"
                        );
                    }
                })
            })
            .collect();
        started.wait();
        let err = transport.close().unwrap_err();
        assert_eq!(
            err.raw_os_error(),
            Some(libc::ENOTTY),
            "release on a non-USB handle = {err}"
        );
        for worker in workers {
            worker.join().unwrap();
        }
        let err = transport.read(&mut [0; 64]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
        transport.close().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn interface_validation() {
        let valid = bulk_descriptors();
        assert_eq!(validate_descriptors(&valid), Ok(()));
        type Mutate = fn(&mut Vec<u8>);
        let cases: [(&str, Mutate); 7] = [
            ("truncated", |b| {
                b.pop();
            }),
            ("wrong protocol", |b| b[16] += 1),
            ("wrong direction", |b| b[27] = 2),
            ("HID endpoint", |b| b[21] = 3),
            ("wrong packet size", |b| b[22] = 32),
            ("duplicate endpoint", |b| b[27] = ENDPOINT_OUT),
            ("missing endpoint", |b| b.truncate(25)),
        ];
        for (name, mutate) in cases {
            let mut descriptors = valid.clone();
            mutate(&mut descriptors);
            assert!(
                validate_descriptors(&descriptors).is_err(),
                "{name}: invalid interface accepted"
            );
        }
    }

    #[test]
    fn discovery_rejects_other_products_with_same_vid_pid() {
        let base = std::env::temp_dir().join(format!("bleriot-sysfs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for (dir, product, serial) in [
            ("1-1", USB_PRODUCT, "PY32-1234"),
            ("1-2", "Another product", "OTHER"),
            ("1-3", USB_PRODUCT, "INCOMPATIBLE"),
        ] {
            let dir = base.join(dir);
            fs::create_dir_all(&dir).unwrap();
            for (name, value) in [
                ("idVendor", "1209"),
                ("idProduct", "7071"),
                ("product", product),
                ("serial", serial),
                ("busnum", "1"),
                ("devnum", "7"),
            ] {
                fs::write(dir.join(name), format!("{value}\n")).unwrap();
            }
            let mut descriptors = bulk_descriptors();
            if serial == "INCOMPATIBLE" {
                descriptors[16] += 1;
            }
            fs::write(dir.join("descriptors"), descriptors).unwrap();
        }
        fs::create_dir_all(base.join("1-1:1.0")).unwrap();
        let devices = enumerate(&base, "/dev/bus/usb").unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(
            (devices[0].serial.as_str(), devices[0].path.as_str()),
            ("PY32-1234", "/dev/bus/usb/001/007")
        );
        assert_eq!(devices[1].serial, "INCOMPATIBLE");
        assert!(
            validate_descriptors(&devices[1].descriptors).is_err(),
            "incompatible firmware must fail at open"
        );
        assert!(
            enumerate(&base.join("missing"), "/dev/bus/usb")
                .unwrap()
                .is_empty()
        );
        fs::remove_dir_all(&base).unwrap();
    }
}
