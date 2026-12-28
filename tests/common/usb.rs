//! USB keyboards as fixture directories that mirror the kernel's sysfs layout.

use super::TempDir;
use splits::protocol::KeyboardState;
use splits::usb::{UsbRoots, scan_usb_keyboards_in};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

// usb_battery_report_desc in zmk-config/src/usb_battery.c, with both report IDs expanded.
pub const DESCRIPTOR: &[u8] = &[
    0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x06, 0x09, 0x20, 0x15, 0x01, 0x25, 0x65,
    0x75, 0x08, 0x95, 0x01, 0x81, 0x02, 0x05, 0x85, 0x09, 0x44, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01,
    0x81, 0x02, 0x75, 0x07, 0x81, 0x03, 0x05, 0x0c, 0x09, 0xe2, 0x75, 0x01, 0x81, 0x02, 0x75, 0x07,
    0x81, 0x03, 0x06, 0x00, 0xff, 0x09, 0x01, 0x85, 0x02, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x03,
    0xb1, 0x02, 0xc0,
];

pub struct UsbFixture {
    pub dir: TempDir,
    pub roots: UsbRoots,
}

impl UsbFixture {
    pub fn new() -> Self {
        let dir = TempDir::new();
        let roots = UsbRoots {
            sys_hidraw: dir.path().join("sys/class/hidraw"),
            dev: dir.path().join("dev"),
        };
        fs::create_dir_all(&roots.sys_hidraw).unwrap();
        fs::create_dir(&roots.dev).unwrap();
        Self { dir, roots }
    }

    pub fn keyboard(&self, port: u8, product: &str) -> PathBuf {
        let usb = self.dir.path().join(format!("sys/devices/usb1/1-{port}"));
        fs::create_dir_all(&usb).unwrap();
        let hub = usb.parent().unwrap();
        fs::write(hub.join("idVendor"), "1d6b\n").unwrap();
        fs::write(hub.join("idProduct"), "0002\n").unwrap();
        fs::write(hub.join("product"), "USB root hub\n").unwrap();
        fs::write(usb.join("idVendor"), "1d50\n").unwrap();
        fs::write(usb.join("idProduct"), "615e\n").unwrap();
        fs::write(usb.join("product"), format!("{product}\n")).unwrap();
        usb
    }

    pub fn interface(&self, usb: &Path, number: u8, minor: u8) -> PathBuf {
        let port = usb.file_name().unwrap().to_str().unwrap();
        let iface = usb.join(format!("{port}:1.{number}"));
        let hid = iface.join(format!("0003:1D50:615E.{minor:04X}"));
        let name = format!("hidraw{minor}");
        let raw = hid.join("hidraw").join(&name);
        fs::create_dir_all(&raw).unwrap();
        fs::write(iface.join("bInterfaceNumber"), format!("{number:02x}\n")).unwrap();
        fs::write(hid.join("report_descriptor"), DESCRIPTOR).unwrap();
        symlink("../..", raw.join("device")).unwrap();
        symlink(raw, self.roots.sys_hidraw.join(&name)).unwrap();
        // A regular file fails HIDIOCGFEATURE, forcing the power_supply fallback.
        fs::File::create(self.roots.dev.join(name)).unwrap();
        hid
    }

    pub fn scan(&self, filter: &str) -> Vec<KeyboardState> {
        scan_usb_keyboards_in(&self.roots.sys_hidraw, &self.roots.dev, filter)
    }
}

pub fn supply(hid: &Path, name: &str, capacity: &str, status: &str) -> PathBuf {
    let path = hid.join("power_supply").join(name);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("capacity"), format!("{capacity}\n")).unwrap();
    fs::write(path.join("status"), format!("{status}\n")).unwrap();
    path
}

/// Make reads of `file` block, like a device that stopped answering.
pub fn stall(file: &Path) {
    fs::remove_file(file).unwrap();
    let path = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

/// Answer the read that waits for a stalled `file`.
pub async fn answer(file: &Path, value: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut pipe = None;
    super::eventually("a reader", std::time::Duration::from_secs(3), async || {
        // Opening without a reader fails instead of blocking.
        pipe = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(file)
            .ok();
        pipe.is_some()
    })
    .await;
    pipe.unwrap().write_all(value.as_bytes()).unwrap();
}
