//! Locating MCP2210 hidraw nodes through sysfs.

use std::fs;
use std::io;
use std::path::Path;

use crate::{Error, PRODUCT_ID, VENDOR_ID};

/// Directory where the kernel lists hidraw devices.
const HIDRAW_CLASS: &str = "/sys/class/hidraw";

/// Returns a stable selector for every connected MCP2210, for automatic dongle
/// assignment.
///
/// A selector is the device's USB serial when it has one, so it survives
/// hidraw renumbering, and otherwise its `/dev/hidraw*` path. Each selector
/// round-trips through [`Device::open`](crate::Device::open). A host without a
/// HID subsystem yields no devices and no error.
pub fn discover() -> Result<Vec<String>, Error> {
    discover_in(Path::new(HIDRAW_CLASS))
}

fn discover_in(class: &Path) -> Result<Vec<String>, Error> {
    let devices = match enumerate(class) {
        Ok(devices) => devices,
        Err(Error::List { error, .. }) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(err) => return Err(err),
    };
    Ok(devices
        .into_iter()
        .map(|dev| {
            if dev.serial.is_empty() {
                dev.devnode
            } else {
                dev.serial
            }
        })
        .collect())
}

/// Maps a selector to a `/dev/hidraw*` node: a `/dev/` path is used as is,
/// `""` picks the first MCP2210, anything else must equal a USB serial.
pub(crate) fn resolve(selector: &str) -> Result<String, Error> {
    resolve_in(Path::new(HIDRAW_CLASS), selector)
}

fn resolve_in(class: &Path, selector: &str) -> Result<String, Error> {
    if selector.starts_with("/dev/") {
        return Ok(selector.to_owned());
    }
    let found = enumerate(class)?
        .into_iter()
        .find(|dev| selector.is_empty() || dev.serial == selector);
    match found {
        Some(dev) => Ok(dev.devnode),
        None if selector.is_empty() => Err(Error::NotFound),
        None => Err(Error::SerialNotFound(selector.to_owned())),
    }
}

/// One MCP2210 hidraw node and its USB serial (empty when it has none).
#[derive(Debug, PartialEq, Eq)]
struct HidDevice {
    devnode: String,
    serial: String,
}

/// Finds every MCP2210 in the hidraw class directory, in file-name order like
/// Go's `os.ReadDir`, so "the first MCP2210" is deterministic.
fn enumerate(class: &Path) -> Result<Vec<HidDevice>, Error> {
    let list_error = |error| Error::List {
        path: class.to_path_buf(),
        error,
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(class).map_err(list_error)? {
        names.push(entry.map_err(list_error)?.file_name());
    }
    names.sort();

    let mut out = Vec::new();
    for name in names {
        let device_dir = class.join(&name).join("device");
        if !uevent_matches(&device_dir.join("uevent"), VENDOR_ID, PRODUCT_ID) {
            continue;
        }
        out.push(HidDevice {
            devnode: Path::new("/dev").join(&name).to_string_lossy().into_owned(),
            serial: usb_serial(&device_dir),
        });
    }
    Ok(out)
}

/// Reports whether a HID uevent file declares the given USB vendor and product.
fn uevent_matches(path: &Path, vendor: u16, product: u16) -> bool {
    match fs::read(path) {
        Ok(data) => hid_id_matches(&String::from_utf8_lossy(&data), vendor, product),
        Err(_) => false,
    }
}

/// Checks the first `HID_ID=` line of uevent text, which looks like
/// `HID_ID=0003:000004D8:000000DE` (bus:vendor:product).
fn hid_id_matches(uevent: &str, vendor: u16, product: u16) -> bool {
    let Some(id) = uevent
        .split('\n')
        .find_map(|line| line.strip_prefix("HID_ID="))
    else {
        return false;
    };
    let fields: Vec<&str> = id.split(':').collect();
    let [_, v, p] = fields[..] else {
        return false;
    };
    match (scan_hex(v), scan_hex(p)) {
        // The IDs are compared as 16-bit values, as the Go driver does.
        (Some(v), Some(p)) => v as u16 == vendor && p as u16 == product,
        _ => false,
    }
}

/// Parses a field like Go's `fmt.Sscanf(field, "%x", &u64)`: skips leading
/// white space, then reads the longest run of hex digits, ignoring the rest.
fn scan_hex(field: &str) -> Option<u64> {
    let field = field.trim_start();
    let end = field
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(field.len());
    u64::from_str_radix(&field[..end], 16).ok()
}

/// Walks up sysfs from a HID device directory and returns the first `serial`
/// attribute found (normally the owning USB device's), or `""` if none.
fn usb_serial(device_dir: &Path) -> String {
    let Ok(dir) = fs::canonicalize(device_dir) else {
        return String::new();
    };
    for dir in dir.ancestors() {
        if dir == Path::new("/") || dir == Path::new(".") || dir.as_os_str().is_empty() {
            break;
        }
        if let Ok(data) = fs::read(dir.join("serial")) {
            return String::from_utf8_lossy(&data).trim().to_owned();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A scratch directory removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "bleriot-mcp2210-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create temp dir");
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const MCP2210_UEVENT: &str = "DRIVER=hid-generic\nHID_ID=0003:000004D8:000000DE\n";

    /// Adds `class/hidraw<n>` whose `device` link points to a HID device below
    /// a USB device directory, like
    /// `/sys/devices/.../usb1/1-2/1-2:1.0/0003:04D8:00DE.0001`.
    fn add_hidraw(root: &Path, name: &str, uevent: &str, serial: Option<&str>) {
        let port = name.trim_start_matches("hidraw");
        let usb = root.join("devices/usb1").join(format!("1-{port}"));
        let hid = usb.join(format!("1-{port}:1.0/0003:04D8:00DE.0001"));
        fs::create_dir_all(&hid).unwrap();
        fs::write(hid.join("uevent"), uevent).unwrap();
        if let Some(serial) = serial {
            fs::write(usb.join("serial"), serial).unwrap();
        }
        let entry = root.join("class").join(name);
        fs::create_dir_all(&entry).unwrap();
        symlink(&hid, entry.join("device")).unwrap();
    }

    /// A class directory holding MCP2210s with and without serials, a foreign
    /// HID device, and names that sort differently as strings and numbers.
    fn fake_sysfs() -> TempDir {
        let root = TempDir::new();
        add_hidraw(&root.0, "hidraw2", MCP2210_UEVENT, Some(" SER2\n"));
        add_hidraw(&root.0, "hidraw10", MCP2210_UEVENT, None);
        add_hidraw(
            &root.0,
            "hidraw1",
            "HID_ID=0003:0000046D:0000C52B\n",
            Some("LOGI"),
        );
        add_hidraw(&root.0, "hidraw0", MCP2210_UEVENT, Some("SER0\n"));
        root
    }

    #[test]
    fn uevent_matches_file() {
        let dir = TempDir::new();
        let path = dir.0.join("uevent");
        fs::write(
            &path,
            "DRIVER=hidraw\nHID_ID=0003:000004D8:000000DE\nHID_NAME=MCP2210\n",
        )
        .unwrap();
        assert!(uevent_matches(&path, VENDOR_ID, PRODUCT_ID));
        assert!(!uevent_matches(&path, 0x1234, 0x5678));
        assert!(!uevent_matches(
            &dir.0.join("missing"),
            VENDOR_ID,
            PRODUCT_ID
        ));
    }

    #[test]
    fn hid_id_parsing_follows_go_sscanf() {
        let matches = |text: &str| hid_id_matches(text, VENDOR_ID, PRODUCT_ID);
        assert!(matches("HID_ID=0003:000004D8:000000DE"));
        assert!(matches("HID_ID=0003:4d8:de"));
        assert!(matches("HID_ID=0003: 04D8:\t00DE"), "leading white space");
        assert!(matches("HID_ID=0003:04D8zz:00DEzz"), "trailing garbage");
        assert!(
            matches("HID_ID=0003:000104D8:000100DE"),
            "16-bit truncation"
        );
        assert!(!matches("HID_ID=0003:+4D8:00DE"), "sign");
        assert!(!matches("HID_ID=0003::00DE"), "empty field");
        assert!(!matches("HID_ID=0003:FFFFFFFFFFFFFFFFF:00DE"), "overflow");
        assert!(!matches("HID_ID=0003:000004D8"), "two fields");
        assert!(!matches("HID_ID=0003:000004D8:000000DE:0"), "four fields");
        assert!(!matches("DRIVER=hid-generic\n"), "no HID_ID");
        assert!(!matches("hid_id=0003:000004D8:000000DE"), "case");
        assert!(
            !matches("HID_ID=0003:0000046D:0000C52B\nHID_ID=0003:000004D8:000000DE"),
            "only the first HID_ID counts"
        );
        assert_eq!(scan_hex("0x4D8"), Some(0), "Go reads only the 0");
    }

    #[test]
    fn enumerate_filters_and_sorts_like_go_read_dir() {
        let root = fake_sysfs();
        let devices = enumerate(&root.0.join("class")).unwrap();
        let want = [
            ("/dev/hidraw0", "SER0"),
            ("/dev/hidraw10", ""),
            ("/dev/hidraw2", "SER2"),
        ];
        let want: Vec<HidDevice> = want
            .iter()
            .map(|&(devnode, serial)| HidDevice {
                devnode: devnode.into(),
                serial: serial.into(),
            })
            .collect();
        assert_eq!(devices, want);
    }

    #[test]
    fn discover_prefers_serials_and_falls_back_to_paths() {
        let root = fake_sysfs();
        let selectors = discover_in(&root.0.join("class")).unwrap();
        assert_eq!(selectors, ["SER0", "/dev/hidraw10", "SER2"]);
    }

    #[test]
    fn discover_without_hid_subsystem_is_empty() {
        let root = TempDir::new();
        assert!(discover_in(&root.0.join("missing")).unwrap().is_empty());
    }

    #[test]
    fn discover_reports_other_list_errors() {
        let root = TempDir::new();
        let file = root.0.join("file");
        fs::write(&file, "").unwrap();
        assert!(matches!(discover_in(&file), Err(Error::List { .. })));
    }

    #[test]
    fn resolve_selectors() {
        let root = fake_sysfs();
        let class = root.0.join("class");
        assert_eq!(resolve_in(&class, "").unwrap(), "/dev/hidraw0");
        assert_eq!(resolve_in(&class, "SER2").unwrap(), "/dev/hidraw2");
        // A serial only matches MCP2210s.
        assert!(matches!(
            resolve_in(&class, "LOGI"),
            Err(Error::SerialNotFound(serial)) if serial == "LOGI"
        ));
        // Paths are taken as is, without enumerating.
        let missing = root.0.join("missing");
        assert_eq!(
            resolve_in(&missing, "/dev/hidraw7").unwrap(),
            "/dev/hidraw7"
        );
    }

    #[test]
    fn resolve_not_found() {
        let root = TempDir::new();
        let class = root.0.join("class");
        fs::create_dir(&class).unwrap();
        assert!(matches!(resolve_in(&class, ""), Err(Error::NotFound)));
        let err = resolve_in(&class, "SER9").unwrap_err();
        assert!(err.is_not_found());
        assert_eq!(
            err.to_string(),
            "mcp2210: no device with serial \"SER9\": mcp2210: device not found"
        );
        // Unlike discover, resolve reports a missing HID subsystem.
        assert!(matches!(
            resolve_in(&root.0.join("missing"), ""),
            Err(Error::List { error, .. }) if error.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn usb_serial_walks_up_to_the_usb_device() {
        let root = TempDir::new();
        add_hidraw(&root.0, "hidraw0", MCP2210_UEVENT, Some("  ABC123 \n"));
        let device_dir = root.0.join("class/hidraw0/device");
        assert_eq!(usb_serial(&device_dir), "ABC123");
        assert_eq!(usb_serial(&root.0.join("class/missing/device")), "");
    }
}
